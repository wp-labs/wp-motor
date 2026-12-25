//! 数据发送逻辑

use super::types::{ParseFailInfo, ParsedDatSet};
use crate::core::parser::WplEngine;
use crate::core::sinks::sync_sink::TrySendStatus;
use crate::core::sinks::sync_sink::traits::RecSyncSink;
use crate::facade::test_helpers::SinkTerminal;
use crate::runtime::actor::constants::ACTOR_IDLE_TICK_MS;
use crate::runtime::errors::err4_send_to_sink;
use crate::sinks::{SinkDataEnum, SinkGroupAgent, SinkInfraAble, SinkPackage, SinkRecUnit};
use orion_error::UnifiedReason;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::time::sleep;
use wp_connector_api::{SinkError, SourceEvent};
use wp_error::error_handling::{ErrorHandlingStrategy, sys_robust_mode};
use wp_model_core::model::{DataField, DataRecord};
use wp_model_core::raw::RawData;
use wpl::{PkgID, WparseError, WparseReason, WparseResult};

/// Build the structured miss record: time / src_key / raw (no error detail).
fn build_miss_record(event: &SourceEvent, fail_info: &ParseFailInfo) -> DataRecord {
    let raw_str = match &event.payload {
        RawData::String(s) => s.clone(),
        RawData::Bytes(b) => String::from_utf8_lossy(b).to_string(),
        RawData::ArcBytes(b) => String::from_utf8_lossy(b).to_string(),
    };

    let mut record = DataRecord::default();
    record.append(DataField::from_chars(
        "time",
        fail_info.timestamp.format("%Y-%m-%d %H:%M:%S").to_string(),
    ));
    record.append(DataField::from_chars("src_key", event.src_key.as_str()));
    record.append(DataField::from_chars("raw", raw_str));
    record
}

/// Pick one replica per distinct sink group.
///
/// `outputs` may contain several replicas of the same group (`parallel > 1`).
/// Within a group we rotate over replicas using `base`; across groups every
/// group gets exactly one copy, so neither replicas nor groups see duplicates.
fn dispatch_targets(outputs: &[SinkGroupAgent], base: usize) -> Vec<usize> {
    let mut groups: Vec<(&str, Vec<usize>)> = Vec::new();
    for (idx, out) in outputs.iter().enumerate() {
        let name = out.conf().name();
        match groups.iter_mut().find(|(n, _)| *n == name.as_str()) {
            Some((_, replicas)) => replicas.push(idx),
            None => groups.push((name.as_str(), vec![idx])),
        }
    }
    groups
        .into_iter()
        .enumerate()
        .map(|(group_idx, (_, replicas))| replicas[base.wrapping_add(group_idx) % replicas.len()])
        .collect()
}

impl WplEngine {
    /// 发送批量处理后的数据
    pub async fn send_batched_data(&self, data: ParsedDatSet) -> WparseResult<()> {
        // 发送失败的数据到 miss sink（infra）
        self.send_miss_packets(data.missed_packets).await?;

        // 发送 residue 数据（infra）
        self.send_residue_data(data.residue_data).await?;

        // 若配置为 skip_sink，则仅保留 infra 通道（miss/residue/monitor/error）
        if crate::engine_flags::skip_sink() {
            return Ok(());
        }

        // 批量发送到业务 sinks
        self.send_to_sink_groups(data.sink_groups).await
    }

    /// 发送失败的数据包
    async fn send_miss_packets(
        &self,
        missed_packets: Vec<(SourceEvent, ParseFailInfo)>,
    ) -> WparseResult<()> {
        for (event, fail_info) in missed_packets {
            info_data!("parse error:{}", fail_info);
            warn_edata!(event.event_id, "event src_key:{}", event.src_key,);

            self.send_miss_event_async(&event, &fail_info).await?;
        }

        Ok(())
    }

    /// 发送 residue 数据
    async fn send_residue_data(&self, residue_data: Vec<(PkgID, String)>) -> WparseResult<()> {
        for (pkg_id, raw_data) in residue_data {
            self.forward_raw_to_infra(|| self.residue(), pkg_id, raw_data)
                .await?;
        }

        Ok(())
    }

    /// 发送到 sink 组
    async fn send_to_sink_groups(
        &self,
        sink_groups: HashMap<String, SinkPackage>,
    ) -> WparseResult<()> {
        for (wpl_key, mut package) in sink_groups {
            if package.is_empty() {
                continue;
            }

            // 查找对应的 pipeline
            for wpl_line in self.pipelines.pipelines() {
                if wpl_line.wpl_key() == &wpl_key {
                    // 更新所有记录的元数据
                    let proc_meta = crate::sinks::ProcMeta::WplName(wpl_key.clone());
                    package.update_meta(proc_meta);

                    // 一个 rule 可能因 item 级订阅绑定多个 sink_group：
                    // 每个组投一份；同一组的 parallel 副本之间轮转。
                    let base = wpl_line.next_dispatch_seq();
                    let targets = dispatch_targets(wpl_line.output(), base);
                    if let Some((last, rest)) = targets.split_last() {
                        for &idx in rest {
                            self.sink_batch(wpl_line.output()[idx].end_point(), package.clone())
                                .await?;
                        }
                        self.sink_batch(wpl_line.output()[*last].end_point(), package)
                            .await?;
                    }
                    break;
                }
            }
        }

        Ok(())
    }

    /// 批量发送到单个 sink
    async fn sink_batch(&self, endp: &SinkTerminal, package: SinkPackage) -> WparseResult<()> {
        if !package.is_empty() {
            match endp {
                SinkTerminal::Channel(sender) => {
                    if let Err(e) = sender.send(package).await {
                        error_dfx!("批量发送失败: {}", e);
                    }
                }
                SinkTerminal::BlackHole(blackhole) => {
                    let units = package.into_inner();
                    let _ = blackhole.try_send_to_sink_batch(units);
                    // BlackHole 总是成功，不需要处理结果
                }
                _ => {
                    // 对于其他类型的 sink，使用默认的批量实现（逐个发送）
                    for unit in package {
                        let status = endp.try_send_record(
                            *unit.id(),
                            unit.meta().clone(),
                            unit.data().clone(),
                        );
                        match status {
                            TrySendStatus::Sended => {}
                            TrySendStatus::Fulfilled(_, _) => {
                                sleep(std::time::Duration::from_millis(ACTOR_IDLE_TICK_MS)).await;
                            }
                            TrySendStatus::Err(e) => {
                                Self::handle_try_send_status(e)?;
                            }
                        }
                    }
                }
            }
        }

        Ok(())
    }

    /// 统一处理 try_send_to_sink 的返回值，隐藏策略与 idle 退让细节
    fn handle_try_send_status(e: Arc<SinkError>) -> WparseResult<()> {
        match err4_send_to_sink(&e, &sys_robust_mode()) {
            ErrorHandlingStrategy::FixRetry => {
                // 这里的错误处理可能需要更复杂的逻辑
                let msg = format!("sink send error (fix_retry): {}", e);
                error_data!("{}", msg);
                Err(WparseError::from(WparseReason::Uvs(
                    UnifiedReason::system_error(),
                )))
            }
            ErrorHandlingStrategy::Throw => {
                let msg = format!("sink send error: {}", e);
                error_data!("{}", msg);
                Err(WparseError::from(WparseReason::Uvs(
                    UnifiedReason::system_error(),
                )))
            }
            ErrorHandlingStrategy::Terminate => Ok(()),
            ErrorHandlingStrategy::Tolerant | ErrorHandlingStrategy::Ignore => Ok(()),
        }
    }

    /// 发送失败的 SourceEvent（结构化字段；错误详情仅留在日志）
    async fn send_miss_event_async(
        &self,
        event: &SourceEvent,
        fail_info: &ParseFailInfo,
    ) -> WparseResult<()> {
        let record = build_miss_record(event, fail_info);
        let pending = SinkDataEnum::Rec(
            crate::sinks::ProcMeta::WplName("miss".to_string()),
            Arc::new(record),
        );
        self.forward_data_to_infra(|| self.miss(), event.event_id, pending)
            .await
    }

    async fn forward_raw_to_infra<F>(
        &self,
        fetch_agent: F,
        pkg_id: PkgID,
        raw: String,
    ) -> WparseResult<()>
    where
        F: Fn() -> SinkGroupAgent,
    {
        self.forward_data_to_infra(fetch_agent, pkg_id, SinkDataEnum::from(raw))
            .await
    }

    async fn forward_data_to_infra<F>(
        &self,
        fetch_agent: F,
        mut pkg_id: PkgID,
        mut pending: SinkDataEnum,
    ) -> WparseResult<()>
    where
        F: Fn() -> SinkGroupAgent,
    {
        loop {
            let status = match pending {
                SinkDataEnum::Raw(body) => {
                    let agent = fetch_agent();
                    agent.end_point().try_send_raw(pkg_id, body)
                }
                SinkDataEnum::Rec(meta, record) => {
                    let agent = fetch_agent();
                    let unit = SinkRecUnit::new(pkg_id, meta, record);
                    agent.end_point().try_send_to_sink(unit)
                }
                SinkDataEnum::FFV(_) => {
                    error_data!("infra raw sink received FFV data, drop it");
                    return Ok(());
                }
            };

            match status {
                TrySendStatus::Sended => return Ok(()),
                TrySendStatus::Fulfilled(id, data) => {
                    pkg_id = id;
                    pending = data;
                    sleep(std::time::Duration::from_millis(ACTOR_IDLE_TICK_MS)).await;
                }
                TrySendStatus::Err(e) => {
                    Self::handle_try_send_status(e)?;
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facade::test_helpers::SinkTerminal;
    use crate::sinks::SinkGroupAgent;
    use wp_conf::structure::{FlexGroup, SinkGroupConf};

    fn agent(group: &str) -> SinkGroupAgent {
        SinkGroupAgent::new(
            SinkGroupConf::Flexi(FlexGroup::test_new(group, "/r")),
            SinkTerminal::null(),
        )
    }

    #[test]
    fn dispatch_targets_rotates_replicas_within_one_group() {
        let outputs = vec![agent("g"), agent("g")];
        assert_eq!(dispatch_targets(&outputs, 0), vec![0]);
        assert_eq!(dispatch_targets(&outputs, 1), vec![1]);
        assert_eq!(dispatch_targets(&outputs, 2), vec![0]);
    }

    #[test]
    fn dispatch_targets_sends_one_copy_per_group() {
        let outputs = vec![agent("a"), agent("a"), agent("b")];
        assert_eq!(dispatch_targets(&outputs, 0), vec![0, 2]);
        assert_eq!(dispatch_targets(&outputs, 1), vec![1, 2]);
        assert_eq!(dispatch_targets(&outputs, 2), vec![0, 2]);
    }

    #[test]
    fn dispatch_targets_handles_empty_output() {
        assert!(dispatch_targets(&[], 0).is_empty());
    }

    #[test]
    fn build_miss_record_keeps_fixed_fields_without_error_detail() {
        use chrono::{TimeZone, Utc};
        use wp_connector_api::Tags;
        use wp_model_core::model::Value;

        let event = SourceEvent::new(
            7,
            "gen_file",
            RawData::String("hello miss".to_string()),
            Arc::new(Tags::new()),
        );
        let mut fail = ParseFailInfo::new(
            "wpl".to_string(),
            WparseError::from(WparseReason::Uvs(UnifiedReason::system_error())),
            1,
        );
        fail.timestamp = Utc.with_ymd_and_hms(2026, 12, 15, 3, 31, 7).unwrap();

        let record = build_miss_record(&event, &fail);
        assert!(matches!(
            record.get_value("time"),
            Some(Value::Chars(v)) if v == "2026-12-15 03:31:07"
        ));
        assert!(matches!(
            record.get_value("src_key"),
            Some(Value::Chars(v)) if v == "gen_file"
        ));
        assert!(matches!(
            record.get_value("raw"),
            Some(Value::Chars(v)) if v == "hello miss"
        ));
        assert!(record.get_value("error").is_none());
        assert!(
            !record
                .items
                .iter()
                .any(|f| f.get_value().to_string().contains("target wpl"))
        );
    }
}
