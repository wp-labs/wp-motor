use crate::facade::test_helpers::SinkTerminal;
use crate::sinks::ProcMeta;
use crate::sinks::SinkRecUnit;

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use crate::core::sinks::sync_sink::RecSyncSink;
use crate::runtime::actor::constants::ACTOR_IDLE_TICK_MS;
use tokio::time::{MissedTickBehavior, interval, sleep};

use wp_stat::ReportVariant;
use wp_stat::StatReq;

use crate::runtime::actor::command::{CmdSubscriber, TaskController};
use crate::stat::metric_collect::MetricCollectors;
use crate::stat::runtime_counters;
use crate::stat::runtime_metric::RuntimeMetrics;
use crate::stat::sink_error_stats;
use crate::stat::{MonRecv, MonSend};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System};
use wp_error::run_error::RunResult;
use wp_log::{info_ctrl, warn_ctrl};
use wp_model_core::model::{DataField, DataRecord};
use wp_stat::StatStage;
use wp_stat::StatTarget;

const MONITOR_CHANNEL_CAP: usize = 4096;
const ENABLE_BACKLOG_JUDGEMENT: bool = false;

/// 隐私统计的指标族名（与 `wp-connectors` 里的注册名一致）。
const PRIVACY_OP_METRIC: &str = "oml_privacy_handled_total";
const PRIVACY_FRAGMENTS_METRIC: &str = "oml_privacy_fragments_total";
const PRIVACY_OP_DIMS: [&str; 5] = ["wp_oml_name", "op", "kind", "outcome", "reason"];
const PRIVACY_FRAGMENT_DIMS: [&str; 3] = ["wp_oml_name", "op", "kind"];
/// 维度基数闸（与 `wp-oml` 的 MAX_SLOTS 同数，约束不同的资源）。
/// `StatCollector` 实际保留 `max × 2` 行，因此 ≤ 约 800 个槽时 0 值行不会被截断。
const PRIVACY_DIM_MAX: usize = 1024;
/// 统计记录里的 `target` 字段。
const PRIVACY_TARGET: &str = "oml_privacy";

#[derive(Clone, Default)]
pub struct MonitorSinkHandle {
    sink: Arc<RwLock<Option<SinkTerminal>>>,
}

impl MonitorSinkHandle {
    pub fn new(sink: Option<SinkTerminal>) -> Self {
        Self {
            sink: Arc::new(RwLock::new(sink)),
        }
    }

    pub fn replace(&self, sink: Option<SinkTerminal>) {
        let mut guard = self
            .sink
            .write()
            .expect("monitor sink handle poisoned on replace");
        *guard = sink;
    }

    pub fn current(&self) -> Option<SinkTerminal> {
        self.sink
            .read()
            .expect("monitor sink handle poisoned on read")
            .clone()
    }
}

pub struct ActorMonitor {
    mon_r: MonRecv,
    mon_s: MonSend,
    cmd_r: CmdSubscriber,
    stat_sec: usize,
    stat_print: bool,
    sink: MonitorSinkHandle,
    //actions: Vec<Action>,
}

impl ActorMonitor {
    pub fn new(
        cmd_r: CmdSubscriber,
        sink: MonitorSinkHandle,
        stat_print: bool,
        stat_sec: usize,
        //actions: Vec<Action>,
    ) -> Self {
        let (mon_s, mon_r) = tokio::sync::mpsc::channel::<ReportVariant>(MONITOR_CHANNEL_CAP);
        Self {
            mon_r,
            mon_s,
            cmd_r,
            sink,
            stat_print,
            stat_sec,
            //actions,
        }
    }
    pub fn send_agent(&self) -> MonSend {
        self.mon_s.clone()
    }

    fn send_window(&self, metrics: &crate::stat::metric_set::MetricSet) {
        let Some(sink) = self.sink.current() else {
            return;
        };
        let time_ms = chrono::Utc::now().timestamp_millis();
        let records = metrics.monitor_records(time_ms);
        let units: Vec<_> = records
            .into_iter()
            .map(|record| SinkRecUnit::new(0, ProcMeta::Null, record.into()))
            .collect();
        if !units.is_empty()
            && let Err(e) = sink.send_to_sink_batch(units)
        {
            warn_data!("sink error:{}", e);
        }
    }

    pub async fn stat_proc(&mut self, reqs: Vec<StatReq>) -> RunResult<()> {
        info_ctrl!(
            "monitor proc start: stat_sec={}, stat_print={}",
            self.stat_sec,
            self.stat_print
        );
        let mut wparse_stat = RuntimeMetrics::default();
        let sink_reqs: Vec<StatReq> = reqs
            .iter()
            .filter(|r| r.stage == StatStage::Sink)
            .cloned()
            .collect();
        wparse_stat.registry(reqs);
        let mut runtime_stat = MetricCollectors::new("__runtime".to_string(), sink_reqs);
        // drop_when_error 的丢弃计数独立采集，不依赖用户在 [[stat.sink]] 中配置的统计项。
        let mut sink_drop_stat = MetricCollectors::new(
            "__sink".to_string(),
            vec![StatReq {
                stage: StatStage::Sink,
                name: "sink_dropped_total".to_string(),
                target: StatTarget::All,
                collect: Vec::new(),
                max: 256,
            }],
        );
        // OML 隐私算子计数：与 __sink 同理，常开且不读 [[stat.*]] 配置。
        // 一个 StatReq 一个指标族（Collector 不能按族区分计数）。
        let mut privacy_op_stat = MetricCollectors::new(
            "__privacy".to_string(),
            vec![StatReq {
                stage: StatStage::Privacy,
                name: PRIVACY_OP_METRIC.to_string(),
                target: StatTarget::All,
                collect: PRIVACY_OP_DIMS.iter().map(|d| d.to_string()).collect(),
                max: PRIVACY_DIM_MAX,
            }],
        );
        let mut privacy_frag_stat = MetricCollectors::new(
            "__privacy".to_string(),
            vec![StatReq {
                stage: StatStage::Privacy,
                name: PRIVACY_FRAGMENTS_METRIC.to_string(),
                target: StatTarget::All,
                collect: PRIVACY_FRAGMENT_DIMS
                    .iter()
                    .map(|d| d.to_string())
                    .collect(),
                max: PRIVACY_DIM_MAX,
            }],
        );
        let mut run_ctrl = TaskController::new("monitor", self.cmd_r.clone(), None);
        info_ctrl!(
            "monitor loop started (stat_sec={}, stat_print={})",
            self.stat_sec,
            self.stat_print
        );
        // 进程内存观测器（轻量）：每个统计窗口打印一次当前 RSS
        let cur_pid = sysinfo::get_current_pid().ok();
        let mut sys = System::new_with_specifics(
            RefreshKind::nothing().with_processes(ProcessRefreshKind::everything()),
        );
        // 用专用 interval 驱动导出，避免原 stat_check_ticks 在不同流量下引起的窗口抖动：
        // 原方案每 10 次循环迭代才检查一次时间，低流量时 10×sleep(50ms)=500ms 延迟，
        // 高流量时迭代无 sleep 则几乎立即检查——两种模式下实际导出窗口相差 ±500ms。
        let mut export_tick = interval(Duration::from_secs(self.stat_sec as u64));
        export_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        export_tick.tick().await; // 消耗立即触发的第一次 tick，保持窗口语义一致
        loop {
            tokio::select! {
                res = self.mon_r.recv() => {
                    match res {
                        Some(x) => { wparse_stat.slice.merge_slice(x); run_ctrl.rec_task_suc(); }
                        None => { info_ctrl!("monitor channel closed; exit"); break; }
                    }
                }
                Ok(cmd) = run_ctrl.cmds_sub_mut().recv() => {
                    info_ctrl!("monitor recv cmd: {}", cmd);
                    run_ctrl.update_cmd(cmd);
                    if run_ctrl.is_stop() {
                        break;
                    }
                }
                _ = sleep(Duration::from_millis(ACTOR_IDLE_TICK_MS)) => {
                    run_ctrl.rec_task_idle();
                    if run_ctrl.is_stop() { break; }
                }
                _ = export_tick.tick() => {
                    let snapshot = runtime_counters::take_snapshot();
                    if !snapshot.is_empty() {
                        runtime_stat.record_task_batch(
                            "__runtime/monitor_send_drop_full",
                            u64_to_usize(snapshot.monitor_send_drop_full),
                        );
                        runtime_stat.record_task_batch(
                            "__runtime/monitor_send_drop_closed",
                            u64_to_usize(snapshot.monitor_send_drop_closed),
                        );
                        runtime_stat.record_task_batch(
                            "__runtime/sink_channel_full",
                            u64_to_usize(snapshot.sink_channel_full),
                        );
                        runtime_stat.record_task_batch(
                            "__runtime/sink_channel_closed",
                            u64_to_usize(snapshot.sink_channel_closed),
                        );
                        merge_collectors_to_slice(&mut runtime_stat, &mut wparse_stat.slice);
                    }
                    drain_sink_error_stats(&mut sink_drop_stat, &mut wparse_stat.slice);
                    export_privacy_stats(
                        &mut privacy_op_stat,
                        &mut privacy_frag_stat,
                        &mut wparse_stat.slice,
                    );
                    if ENABLE_BACKLOG_JUDGEMENT {
                        emit_backlog_judgement(&wparse_stat.slice, snapshot, self.stat_print);
                    }
                    // 打印一次进程内存（RSS）快照，辅助定位"背压导致的堆积"
                    if let Some(pid) = cur_pid {
                        // 只刷新当前进程，避免 ProcessesToUpdate::All 全量扫描引入不固定的 syscall 开销
                        let _ = sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
                        if let Some(p) = sys.process(pid) {
                            let rss_mb = (p.memory() as f64) / (1024.0 * 1024.0);
                            info_mtrc!("mem: rss={:.1} MiB", rss_mb);
                        }
                    }
                    if self.stat_print {
                        println!("interval stat:");
                        wparse_stat.slice.show_table();
                        println!("sum stat:");
                        wparse_stat.total.show_table();
                    }
                    // 终端表仍按原时机打印本窗和上一窗累计；随后合并并导出进程累计。
                    wparse_stat.sum_up();
                    if run_ctrl.not_alone() {
                        self.send_window(&wparse_stat.total);
                    }
                }
            }
        }
        // 退出前进行一次快速"尾部排空"：尽可能合并缓冲区中剩余的统计片段，避免出现"最后一单元未完成"的不完整统计。
        while let Ok(x) = self.mon_r.try_recv() {
            wparse_stat.slice.merge_slice(x);
        }
        let snapshot = runtime_counters::take_snapshot();
        if !snapshot.is_empty() {
            runtime_stat.record_task_batch(
                "__runtime/monitor_send_drop_full",
                u64_to_usize(snapshot.monitor_send_drop_full),
            );
            runtime_stat.record_task_batch(
                "__runtime/monitor_send_drop_closed",
                u64_to_usize(snapshot.monitor_send_drop_closed),
            );
            runtime_stat.record_task_batch(
                "__runtime/sink_channel_full",
                u64_to_usize(snapshot.sink_channel_full),
            );
            runtime_stat.record_task_batch(
                "__runtime/sink_channel_closed",
                u64_to_usize(snapshot.sink_channel_closed),
            );
            merge_collectors_to_slice(&mut runtime_stat, &mut wparse_stat.slice);
        }
        drain_sink_error_stats(&mut sink_drop_stat, &mut wparse_stat.slice);
        // 退出前先把隐私计数并入尚未发送的尾窗。
        export_privacy_stats(
            &mut privacy_op_stat,
            &mut privacy_frag_stat,
            &mut wparse_stat.slice,
        );
        if ENABLE_BACKLOG_JUDGEMENT {
            emit_backlog_judgement(&wparse_stat.slice, snapshot, self.stat_print);
        }
        // 尾窗同样先并入进程累计，再导出累计快照。
        wparse_stat.sum_up();
        self.send_window(&wparse_stat.total);
        if self.stat_print {
            println!("\n\n============================ total stat ==============================");
            wparse_stat.total.show_table();
            /*
            let tdc_vec = wparse_stat.total.conv_to_tdc();
            for mut tdc in tdc_vec {
                self.action_proc(UseCase::ParsEndSum, &mut tdc);
            }
             */
            sleep(std::time::Duration::from_millis(100)).await;
        }
        info_ctrl!("monitor proc end (total_events={})", run_ctrl.total_count());
        Ok(())
    }
}

fn u64_to_usize(v: u64) -> usize {
    v.min(usize::MAX as u64) as usize
}

fn merge_collectors_to_slice(
    collectors: &mut MetricCollectors,
    slice: &mut crate::stat::metric_set::MetricSet,
) {
    for collector in collectors.items.iter_mut() {
        slice.merge_slice(ReportVariant::Stat(collector.collect_stat()));
    }
}

/// 把 OML 隐私算子的增量叠进统计管道。
///
/// 与 `runtime_counters` 的分工完全同构：进程级 atomic → 快照 → 灌进 `MetricCollectors`。
/// 0 值行也要写：只有这样才能让「已声明但本窗口没跑」在指标上表现为稳定的 0 线。
fn export_privacy_stats(
    op_stat: &mut MetricCollectors,
    frag_stat: &mut MetricCollectors,
    slice: &mut crate::stat::metric_set::MetricSet,
) {
    let snapshots = oml::core::privacy_stats::snapshot();
    if snapshots.is_empty() {
        return;
    }
    for snap in snapshots {
        let base = DataRecord::from(vec![
            DataField::from_chars("wp_oml_name", snap.model.as_ref()),
            DataField::from_chars("op", snap.op.name()),
            DataField::from_chars("kind", snap.kind),
        ]);
        for row in snap.rows() {
            let mut dim = base.clone();
            dim.append(DataField::from_chars("outcome", row.outcome));
            dim.append(DataField::from_chars("reason", row.reason));
            op_stat.record_task_record_n(PRIVACY_TARGET, &dim, u64_to_usize(row.count));
        }
        if snap.op.supports_scan() {
            frag_stat.record_task_record_n(PRIVACY_TARGET, &base, u64_to_usize(snap.fragments));
        }
    }
    merge_collectors_to_slice(op_stat, slice);
    merge_collectors_to_slice(frag_stat, slice);
}

/// 把丢弃的窗口增量写进统计表，并输出一行带最近错误的汇总。
fn drain_sink_error_stats(
    collectors: &mut MetricCollectors,
    slice: &mut crate::stat::metric_set::MetricSet,
) {
    let windows = sink_error_stats::take_window();
    if windows.is_empty() {
        return;
    }
    for snap in windows {
        collectors.record_task_batch(snap.sink.as_str(), u64_to_usize(snap.dropped_window));
        warn_ctrl!(
            "sink '{}' dropped: window={} total={} last_error_at={} last_error={}",
            snap.sink,
            snap.dropped_window,
            snap.dropped_total,
            snap.last_error_at
                .as_ref()
                .map(|t| t.to_rfc3339())
                .unwrap_or_default(),
            snap.last_error.as_deref().unwrap_or("")
        );
    }
    merge_collectors_to_slice(collectors, slice);
}

#[derive(Debug)]
struct BacklogRow {
    group: String,
    recv: u64,
    out: u64,
    backlog: i64,
}

fn emit_backlog_judgement(
    set: &crate::stat::metric_set::MetricSet,
    rt: runtime_counters::RuntimeCounterSnapshot,
    verbose: bool,
) {
    let mut recv_by_group: BTreeMap<String, u64> = BTreeMap::new();
    let mut out_by_group: BTreeMap<String, u64> = BTreeMap::new();

    for report in set.units() {
        if report.get_req().stage != StatStage::Sink {
            continue;
        }
        let target = report.target_display();
        if target.starts_with("__runtime") {
            continue;
        }
        let amount: u64 = report.get_data().iter().map(|r| r.stat.success).sum();
        if amount == 0 {
            continue;
        }

        if target.ends_with("@recv") {
            let group = if let Some((group, _)) = target.split_once('#') {
                group
            } else {
                target.trim_end_matches("@recv")
            };
            *recv_by_group.entry(group.to_string()).or_insert(0) += amount;
            continue;
        }
        if let Some((group, _)) = target.split_once('/') {
            *out_by_group.entry(group.to_string()).or_insert(0) += amount;
        }
    }

    let mut result = Vec::new();
    for (group, recv) in &recv_by_group {
        let out = out_by_group.get(group).copied().unwrap_or(0);
        result.push(BacklogRow {
            group: group.clone(),
            recv: *recv,
            out,
            backlog: (*recv as i64) - (out as i64),
        });
    }
    if result.is_empty() {
        return;
    }
    result.sort_by(|a, b| {
        b.backlog
            .cmp(&a.backlog)
            .then_with(|| a.group.cmp(&b.group))
    });

    let has_runtime_bp = rt.monitor_send_drop_full > 0
        || rt.monitor_send_drop_closed > 0
        || rt.sink_channel_full > 0;
    let has_backlog = result.iter().any(|row| row.backlog > 0);
    if !verbose && !has_runtime_bp && !has_backlog {
        return;
    }
    info_ctrl!(
        "backlog/runtime: monitor_drop_full={} monitor_drop_closed={} sink_ch_full={} sink_ch_closed={}",
        rt.monitor_send_drop_full,
        rt.monitor_send_drop_closed,
        rt.sink_channel_full,
        rt.sink_channel_closed
    );
    for row in result {
        let status = if row.backlog <= 0 {
            "OK"
        } else if rt.sink_channel_full > 0 || rt.monitor_send_drop_full > 0 {
            "BACKLOG+BP"
        } else {
            "BACKLOG"
        };
        if status == "OK" {
            info_ctrl!(
                "backlog: group={} recv={} out={} delta={} status={}",
                row.group,
                row.recv,
                row.out,
                row.backlog,
                status
            );
        } else {
            warn_ctrl!(
                "backlog: group={} recv={} out={} delta={} status={}",
                row.group,
                row.recv,
                row.out,
                row.backlog,
                status
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::actor::TaskGroup;
    use crate::runtime::actor::signal::ShutdownCmd;
    use tokio::sync::mpsc;
    use tokio::time::Duration;
    use wp_stat::{StatRecorder, StatReq, StatTarget};

    /// 多个用例都会 drain 进程级隐私计数注册表，必须串行。
    /// `stat_proc` 每轮都会 `snapshot()` 取走增量，启动 monitor 的用例也要拿这把锁。
    static PRIVACY_STATS_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn privacy_stats_export_keeps_zero_lines() {
        use oml::core::privacy_stats::{self, Op, Outcome};
        use wp_stat::SliceMetrics;

        let _g = PRIVACY_STATS_LOCK.lock().await;
        // 注册表是进程级共享的：用独占模型名，不与其他用例交叉。
        let model = "monitor_privacy_zero_line";
        let slot = privacy_stats::declare(model, Op::MaskText, "pii");
        slot.record(Outcome::Applied, 3);
        slot.record(Outcome::NoMatch, 0);

        let mut op_stat = privacy_op_collectors();
        let mut frag_stat = privacy_fragment_collectors();
        let mut slice = crate::stat::metric_set::MetricSet::default();

        export_privacy_stats(&mut op_stat, &mut frag_stat, &mut slice);

        let op_report = slice
            .units()
            .iter()
            .find(|r| r.get_name() == PRIVACY_OP_METRIC)
            .expect("handled report is exported");
        let key = |outcome: &str, reason: &str| {
            format!("{PRIVACY_TARGET}@{model},mask_text,pii,{outcome},{reason}")
        };
        let row_total = |outcome: &str, reason: &str| {
            op_report
                .get_data()
                .iter()
                .find(|r| r.slices_key() == key(outcome, reason))
                .map(|r| r.get_total())
                .unwrap_or_else(|| panic!("row {outcome}/{reason} should exist"))
        };
        // `applied` 计的是「值次数」，片段数在另一条指标里。
        assert_eq!(row_total("applied", "none"), 1);
        assert_eq!(row_total("no_match", "none"), 1);
        // 0 值行也要存在：否则面板上看不到「配了但没跑」。
        assert_eq!(row_total("empty", "none"), 0);
        assert_eq!(row_total("error", "type_mismatch"), 0);
        assert_eq!(row_total("error", "secret_missing"), 0);
        // 同一测试二进制里其它用例解析的 OML 也会声明槽并被本快照带出，
        // 因此这里只看带本模型名的行。
        let prefix = format!("{PRIVACY_TARGET}@{model},");
        let mine = op_report
            .get_data()
            .iter()
            .filter(|r| r.slices_key().starts_with(&prefix))
            .count();
        assert_eq!(mine, 5, "mask_text exports five outcome/reason rows");

        let frag_report = slice
            .units()
            .iter()
            .find(|r| r.get_name() == PRIVACY_FRAGMENTS_METRIC)
            .expect("fragments report is exported");
        let frag = frag_report
            .get_data()
            .iter()
            .find(|r| r.slices_key() == format!("{PRIVACY_TARGET}@{model},mask_text,pii"))
            .expect("fragments row");
        assert_eq!(frag.get_total(), 3);
    }

    /// 完整回路：OML 解析（声明槽）→ 算子求值（计数）→ monitor 导出（记录）。
    ///
    /// 这是唯一一个跨「解析期 / 运行期 / 导出」的回环用例：其它用例只覆其中一段。
    #[tokio::test]
    async fn privacy_stats_end_to_end_from_oml_to_records() {
        use oml::core::AsyncDataTransformer;
        use wp_knowledge::cache::FieldQueryCache;
        use wp_stat::SliceMetrics;

        let _g = PRIVACY_STATS_LOCK.lock().await;
        let oml_src = r#"
name : monitor_privacy_e2e
---
mobile : chars = read(mobile) | mask(mobile) ;
log    : chars = read(log) | mask_text(pii) ;
"#;
        let mut data: &str = oml_src;
        let model = oml::parser::oml_parse_raw(&mut data)
            .await
            .expect("parse oml");
        let src = DataRecord::from(vec![
            DataField::from_chars("mobile", "13800138000"),
            DataField::from_chars("log", "mail=alice@example.com"),
        ]);
        let mut cache = FieldQueryCache::default();
        let _out = model.transform_ref_async(&src, &mut cache).await;

        let mut op_stat = privacy_op_collectors();
        let mut frag_stat = privacy_fragment_collectors();
        let mut slice = crate::stat::metric_set::MetricSet::default();
        export_privacy_stats(&mut op_stat, &mut frag_stat, &mut slice);

        let op_report = slice
            .units()
            .iter()
            .find(|r| r.get_name() == PRIVACY_OP_METRIC)
            .expect("handled report");
        let row_total = |op: &str, kind: &str, outcome: &str| {
            let key = format!("{PRIVACY_TARGET}@monitor_privacy_e2e,{op},{kind},{outcome},none");
            op_report
                .get_data()
                .iter()
                .find(|r| r.slices_key() == key)
                .map(|r| r.get_total())
                .unwrap_or_else(|| panic!("missing row {key}"))
        };
        assert_eq!(row_total("mask", "mobile", "applied"), 1);
        assert_eq!(row_total("mask_text", "pii", "applied"), 1);

        let frag_report = slice
            .units()
            .iter()
            .find(|r| r.get_name() == PRIVACY_FRAGMENTS_METRIC)
            .expect("fragments report");
        let frag = frag_report
            .get_data()
            .iter()
            .find(|r| {
                r.slices_key() == format!("{PRIVACY_TARGET}@monitor_privacy_e2e,mask_text,pii")
            })
            .expect("fragments row");
        assert_eq!(frag.get_total(), 1, "one mail fragment");
    }

    fn privacy_op_collectors() -> MetricCollectors {
        MetricCollectors::new(
            "__privacy".to_string(),
            vec![StatReq {
                stage: StatStage::Privacy,
                name: PRIVACY_OP_METRIC.to_string(),
                target: StatTarget::All,
                collect: PRIVACY_OP_DIMS.iter().map(|d| d.to_string()).collect(),
                max: PRIVACY_DIM_MAX,
            }],
        )
    }

    fn privacy_fragment_collectors() -> MetricCollectors {
        MetricCollectors::new(
            "__privacy".to_string(),
            vec![StatReq {
                stage: StatStage::Privacy,
                name: PRIVACY_FRAGMENTS_METRIC.to_string(),
                target: StatTarget::All,
                collect: PRIVACY_FRAGMENT_DIMS
                    .iter()
                    .map(|d| d.to_string())
                    .collect(),
                max: PRIVACY_DIM_MAX,
            }],
        )
    }

    #[test]
    fn sink_drop_stats_are_exported_per_window() {
        use wp_stat::SliceMetrics;

        // 窗口是进程级共享的：与 sink_error_stats 的窗口测试互斥。
        let _guard = crate::stat::sink_error_stats::test_lock();
        let sink = "/sink/monitor/drop_window";
        let mut collectors = MetricCollectors::new(
            "__sink".to_string(),
            vec![StatReq {
                stage: StatStage::Sink,
                name: "sink_dropped_total".to_string(),
                target: StatTarget::All,
                collect: Vec::new(),
                max: 256,
            }],
        );
        let mut slice = crate::stat::metric_set::MetricSet::default();

        crate::stat::sink_error_stats::record_failure(sink, 3, "boom");
        drain_sink_error_stats(&mut collectors, &mut slice);

        let report = slice
            .units()
            .iter()
            .find(|r| r.get_name() == "sink_dropped_total")
            .expect("drop report is exported");
        let row = report
            .get_data()
            .iter()
            .find(|r| r.slices_key().starts_with(sink))
            .expect("per-sink row");
        assert_eq!(row.get_total(), 3);

        // 窗口被取走后不再重复上报。
        let before = slice.units().len();
        drain_sink_error_stats(&mut collectors, &mut slice);
        assert_eq!(slice.units().len(), before);
    }

    #[test]
    fn monitor_metrics_preserve_targets_and_protect_reserved_fields() {
        let mut slice = crate::stat::metric_set::MetricSet::default();
        let mut collector = wp_stat::StatCollector::new(
            "worker".into(),
            StatReq {
                stage: StatStage::Pick,
                name: "pick_stat".into(),
                target: StatTarget::All,
                collect: vec![
                    "source_type".into(),
                    "wp_access_ip".into(),
                    "instance".into(),
                    "ts".into(),
                ],
                max: 8,
            },
        );
        for (target, source_name) in [("host@a", "gateway-a"), ("host@b", "gateway-b")] {
            let mut dim = wp_stat::DataDim::from("kafka");
            dim.push(Some(source_name.into()));
            dim.push(Some("fake".into()));
            dim.push(Some("invalid".into()));
            collector.record_task_n(target, dim, 3);
        }
        slice.merge_slice(ReportVariant::Stat(collector.collect_stat()));
        let rows = slice.monitor_records(1798020001234);
        assert_eq!(rows.len(), 2);
        let mut labels = Vec::new();
        for row in rows {
            assert_eq!(
                row.get_field_owned("__name__"),
                Some(DataField::from_chars("__name__", "wparse_receive_data"))
            );
            assert_eq!(
                row.get_field_owned("values"),
                Some(DataField::from_int("values", 3))
            );
            assert_eq!(
                row.get_field_owned("ts"),
                Some(DataField::from_int("ts", 1798020001234))
            );
            assert_eq!(
                row.get_field_owned("instance"),
                Some(DataField::from_chars(
                    "instance",
                    std::process::id().to_string()
                ))
            );
            assert_eq!(
                row.get_field_owned("source_type"),
                Some(DataField::from_chars("source_type", "kafka"))
            );
            let access_ip = row.get2("wp_access_ip").unwrap().get_value().to_string();
            assert_eq!(
                row.get2("source_name").unwrap().get_value().to_string(),
                access_ip
            );
            assert!(row.get2("stage").is_none());
            assert!(row.get2("name").is_none());
            assert!(row.get2("value").is_none());
            assert!(row.get2("time").is_none());
            labels.push(access_ip);
        }
        labels.sort();
        assert_eq!(labels, ["gateway-a", "gateway-b"]);
    }

    #[test]
    fn monitor_metrics_add_source_name_from_target_without_access_ip() {
        let mut slice = crate::stat::metric_set::MetricSet::default();
        let mut collector = wp_stat::StatCollector::new(
            "worker".into(),
            StatReq {
                stage: StatStage::Pick,
                name: "pick_stat".into(),
                target: StatTarget::All,
                collect: vec!["source_type".into()],
                max: 8,
            },
        );
        collector.record_task_n("gateway-a", wp_stat::DataDim::from("file"), 2);
        slice.merge_slice(ReportVariant::Stat(collector.collect_stat()));
        let rows = slice.monitor_records(1798020001234);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert!(row.get2("wp_access_ip").is_none());
        assert_eq!(
            row.get_field_owned("source_name"),
            Some(DataField::from_chars("source_name", "gateway-a"))
        );
        assert_eq!(
            row.get_field_owned("source_type"),
            Some(DataField::from_chars("source_type", "file"))
        );
    }

    #[test]
    fn monitor_metrics_skip_sink_group_recv_targets() {
        let mut slice = crate::stat::metric_set::MetricSet::default();
        let sink_req = StatReq {
            stage: StatStage::Sink,
            name: "sink_stat".into(),
            target: StatTarget::All,
            collect: vec!["sink_group".into(), "sink_name".into()],
            max: 8,
        };

        let mut recv = wp_stat::StatCollector::new("demo@recv".into(), sink_req.clone());
        recv.record_task_n_unit("demo@recv", 8);
        slice.merge_slice(ReportVariant::Stat(recv.collect_stat()));

        let mut replica = wp_stat::StatCollector::new("demo#0@recv".into(), sink_req.clone());
        replica.record_task_n_unit("demo#0@recv", 3);
        slice.merge_slice(ReportVariant::Stat(replica.collect_stat()));

        let mut sent = wp_stat::StatCollector::new("demo/json".into(), sink_req);
        let mut dim = wp_stat::DataDim::from("demo");
        dim.push(Some("json".into()));
        sent.record_task_n("demo/json", dim, 8);
        slice.merge_slice(ReportVariant::Stat(sent.collect_stat()));

        let rows = slice.monitor_records(1798020001234);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(
            row.get_field_owned("__name__"),
            Some(DataField::from_chars("__name__", "wparse_send_to_sink"))
        );
        assert_eq!(
            row.get_field_owned("values"),
            Some(DataField::from_int("values", 8))
        );
        assert_eq!(
            row.get_field_owned("sink_group"),
            Some(DataField::from_chars("sink_group", "demo"))
        );
        assert_eq!(
            row.get_field_owned("sink_name"),
            Some(DataField::from_chars("sink_name", "json"))
        );
    }

    #[tokio::test]
    async fn monitor_drains_only_pending_sink_success_on_stop() {
        let _privacy = PRIVACY_STATS_LOCK.lock().await;
        let (tx, mut rx) = mpsc::channel(4);
        let group = TaskGroup::new("monitor-tail", ShutdownCmd::Immediate);
        let mut monitor = ActorMonitor::new(
            group.subscribe(),
            MonitorSinkHandle::new(Some(SinkTerminal::Channel(tx))),
            false,
            60,
        );
        let mut collector = wp_stat::StatCollector::new(
            "output".into(),
            StatReq {
                stage: StatStage::Sink,
                name: "sink_stat".into(),
                target: StatTarget::All,
                collect: vec![],
                max: 8,
            },
        );
        collector.record_begin("out", ());
        collector.record_task("out", ());
        monitor
            .send_agent()
            .try_send(ReportVariant::Stat(collector.collect_stat()))
            .unwrap();
        group.cmd_stop_now().await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), monitor.stat_proc(vec![]))
            .await
            .unwrap()
            .unwrap();
        let package = rx.try_recv().unwrap();
        for unit in &package {
            assert!(unit.data().get2("__name__").is_some());
            assert!(unit.data().get2("name").is_none());
            assert!(unit.data().get2("stage").is_none());
        }
        let metric = package
            .iter()
            .map(|u| u.data())
            .find(|row| {
                row.get_field_owned("__name__")
                    == Some(DataField::from_chars("__name__", "wparse_send_to_sink"))
            })
            .unwrap();
        assert_eq!(
            metric.get_field_owned("values"),
            Some(DataField::from_int("values", 1))
        );
        assert_eq!(
            metric.get_field_owned("instance"),
            Some(DataField::from_chars(
                "instance",
                std::process::id().to_string()
            ))
        );
        assert!(rx.try_recv().is_err());
    }

    fn sample_sink_stat() -> wp_stat::StatReport {
        let req = StatReq {
            stage: StatStage::Sink,
            name: "sink_stat".into(),
            target: StatTarget::All,
            collect: vec!["sink_group".into(), "sink_name".into()],
            max: 8,
        };
        let mut collector = wp_stat::StatCollector::new("demo/json".into(), req);
        let mut dim = wp_stat::DataDim::from("demo");
        dim.push(Some("json".into()));
        collector.record_task_n("demo/json", dim, 1);
        collector.collect_stat()
    }

    #[tokio::test]
    async fn monitor_sink_handle_can_be_replaced() {
        let _privacy = PRIVACY_STATS_LOCK.lock().await;
        let (old_tx, mut old_rx) = mpsc::channel(4);
        let (new_tx, mut new_rx) = mpsc::channel(4);
        let sink = MonitorSinkHandle::new(Some(SinkTerminal::Channel(old_tx)));
        let group = TaskGroup::new("monitor-test", ShutdownCmd::Immediate);
        let mut monitor = ActorMonitor::new(group.subscribe(), sink.clone(), false, 1);

        let mon_send = monitor.send_agent();
        let task = tokio::spawn(async move {
            monitor
                .stat_proc(vec![StatReq {
                    stage: wp_stat::StatStage::Sink,
                    name: "sink_stat".to_string(),
                    target: StatTarget::All,
                    collect: vec!["sink_group".into(), "sink_name".into()],
                    max: 8,
                }])
                .await
                .expect("monitor stat proc");
        });

        mon_send
            .try_send(wp_stat::ReportVariant::Stat(sample_sink_stat()))
            .expect("send first stat");

        let first = tokio::time::timeout(Duration::from_secs(2), old_rx.recv())
            .await
            .expect("old sink should receive stat")
            .expect("old sink package");
        assert!(
            !first.is_empty(),
            "old sink should receive non-empty package"
        );

        sink.replace(Some(SinkTerminal::Channel(new_tx)));

        mon_send
            .try_send(wp_stat::ReportVariant::Stat(sample_sink_stat()))
            .expect("send second stat");

        let second = tokio::time::timeout(Duration::from_secs(2), new_rx.recv())
            .await
            .expect("new sink should receive stat")
            .expect("new sink package");
        assert!(
            !second.is_empty(),
            "new sink should receive non-empty package after replacement"
        );

        group.cmd_stop_now().await.expect("stop monitor");
        task.await.expect("monitor task join");
    }

    fn pick_stat_req() -> StatReq {
        StatReq {
            stage: StatStage::Pick,
            name: "pick_stat".into(),
            target: StatTarget::All,
            collect: vec!["source_type".into()],
            max: 8,
        }
    }

    fn pick_report(count: usize) -> ReportVariant {
        let mut collector = wp_stat::StatCollector::new("tcp_1".into(), pick_stat_req());
        collector.record_task_n("tcp_1", wp_stat::DataDim::from("tcp"), count);
        ReportVariant::Stat(collector.collect_stat())
    }

    fn metric_values(package: &[SinkRecUnit], name: &str) -> Vec<i64> {
        package
            .iter()
            .map(|unit| unit.data())
            .filter(|row| {
                row.get_field_owned("__name__") == Some(DataField::from_chars("__name__", name))
            })
            .map(|row| {
                row.get2("values")
                    .and_then(|field| field.get_value().to_string().parse().ok())
                    .unwrap_or(-1)
            })
            .collect()
    }

    #[tokio::test]
    async fn monitor_exports_process_cumulative_values_across_windows() {
        let _privacy = PRIVACY_STATS_LOCK.lock().await;
        let (tx, mut rx) = mpsc::channel(8);
        let group = TaskGroup::new("monitor-cumulative", ShutdownCmd::Immediate);
        let mut monitor = ActorMonitor::new(
            group.subscribe(),
            MonitorSinkHandle::new(Some(SinkTerminal::Channel(tx))),
            false,
            1,
        );
        let mon_send = monitor.send_agent();
        let task = tokio::spawn(async move {
            monitor
                .stat_proc(vec![pick_stat_req()])
                .await
                .expect("monitor stat proc");
        });

        mon_send.try_send(pick_report(3)).expect("first window");
        let first = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("first export")
            .expect("first package");
        assert_eq!(metric_values(&first, "wparse_receive_data"), vec![3]);

        mon_send.try_send(pick_report(2)).expect("second window");
        let second = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("second export")
            .expect("second package");
        assert_eq!(metric_values(&second, "wparse_receive_data"), vec![5]);

        let idle = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("idle export")
            .expect("idle package");
        assert_eq!(metric_values(&idle, "wparse_receive_data"), vec![5]);
        let idle_row = idle
            .iter()
            .map(|unit| unit.data())
            .find(|row| {
                row.get_field_owned("__name__")
                    == Some(DataField::from_chars("__name__", "wparse_receive_data"))
            })
            .expect("idle pick series");
        assert_eq!(
            idle_row.get_field_owned("source_type"),
            Some(DataField::from_chars("source_type", "tcp"))
        );
        assert_eq!(
            idle_row.get_field_owned("source_name"),
            Some(DataField::from_chars("source_name", "tcp_1"))
        );

        group.cmd_stop_now().await.expect("stop monitor");
        task.await.expect("monitor task join");
    }

    #[tokio::test]
    async fn monitor_stop_tail_accumulates_into_process_total() {
        let _privacy = PRIVACY_STATS_LOCK.lock().await;
        let (tx, mut rx) = mpsc::channel(8);
        let group = TaskGroup::new("monitor-tail-cumulative", ShutdownCmd::Immediate);
        let mut monitor = ActorMonitor::new(
            group.subscribe(),
            MonitorSinkHandle::new(Some(SinkTerminal::Channel(tx))),
            false,
            1,
        );
        let mon_send = monitor.send_agent();
        let task = tokio::spawn(async move {
            monitor
                .stat_proc(vec![pick_stat_req()])
                .await
                .expect("monitor stat proc");
        });

        mon_send.try_send(pick_report(3)).expect("first window");
        let first = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("first export")
            .expect("first package");
        assert_eq!(metric_values(&first, "wparse_receive_data"), vec![3]);

        mon_send.try_send(pick_report(2)).expect("tail window");
        group.cmd_stop_now().await.expect("stop monitor");
        let tail = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("tail export")
            .expect("tail package");
        assert_eq!(metric_values(&tail, "wparse_receive_data"), vec![5]);
        task.await.expect("monitor task join");
    }

    #[tokio::test]
    async fn monitor_stop_completes_when_sink_channel_already_closed() {
        let _privacy = PRIVACY_STATS_LOCK.lock().await;
        let (tx, rx) = mpsc::channel(4);
        drop(rx);
        let group = TaskGroup::new("monitor-closed-tail", ShutdownCmd::Immediate);
        let mut monitor = ActorMonitor::new(
            group.subscribe(),
            MonitorSinkHandle::new(Some(SinkTerminal::Channel(tx))),
            false,
            60,
        );
        monitor
            .send_agent()
            .try_send(ReportVariant::Stat(sample_sink_stat()))
            .unwrap();
        group.cmd_stop_now().await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), monitor.stat_proc(vec![]))
            .await
            .unwrap()
            .unwrap();
    }
}
