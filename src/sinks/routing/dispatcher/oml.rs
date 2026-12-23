use std::sync::Arc;

use super::SinkDispatcher;
// trait for .send_to_sink on SinkTerminal
use crate::core::parser::global_tags::apply_global_tags;
use crate::sinks::InfraSinkAgent;
use crate::sinks::prelude::*;
// PkgID, info/debug macros
use crate::resources::ResolvedSet;
use crate::sinks::ProcMeta;
use crate::sinks::SinkRecUnit;
use oml::core::AsyncDataTransformer;
// std::collections used to be required for HashMap-based fanout; kept minimal now
use wp_connector_api::SinkResult;
use wp_data_model::conditions::evaluate_expression;
use wp_knowledge::cache::FieldQueryCache;
use wp_model_core::model::{DataField, DataRecord};

// 说明：原实现通过构建 HashMap<name, DataRecord> 聚合每个 sink 的待投递数据，
// 这会导致对同一条记录进行 N 次 clone（每命中一个 sink 就 clone 一次），
// 还伴随一次 HashMap 的构建/查找开销。为降低开销，改为：
// 1) 仅执行一次 OML 变换，得到“基准记录” base；
// 2) 根据 cond 计算命中的 sink 列表；
// 3) 对除最后一个命中的 sink 之外的目标执行 `base.clone()`，最后一个直接 move `base`，
//    从而把 clone 次数从 N 降到 N-1；
// 4) 取消中间 HashMap 构造，直接生成目标下发列表。
//
struct TransformedRecUnit {
    pkg_id: PkgID,
    meta: ProcMeta,
    record: DataRecord,
}

impl TransformedRecUnit {
    fn new(pkg_id: PkgID, meta: ProcMeta, record: DataRecord) -> Self {
        Self {
            pkg_id,
            meta,
            record,
        }
    }

    fn into_parts(self) -> (PkgID, ProcMeta, DataRecord) {
        (self.pkg_id, self.meta, self.record)
    }
}

impl SinkDispatcher {
    fn has_conditions(&self) -> bool {
        self.sinks.iter().any(|sink| sink.get_cond().is_some())
    }
    // OML set selection by rule. 一条 rule 仍只选一个 set（最长匹配优先）。
    fn get_match_set(&self, rule: &ProcMeta) -> Option<&ResolvedSet> {
        let ProcMeta::WplName(r) = rule else {
            return None;
        };
        let mut best: Option<&ResolvedSet> = None;
        let mut best_len: Option<usize> = None;
        for resolved in self.res.sets() {
            if let Some(len) = resolved.set().best_match_len(r)
                && best_len.is_none_or(|current| len > current)
            {
                best = Some(resolved);
                best_len = Some(len);
            }
        }
        best
    }

    async fn run_oml_pipeline_vec_async(
        &self,
        wpl_meta: &ProcMeta,
        input: Vec<SinkRecUnit>,
        cache: &mut FieldQueryCache,
    ) -> SinkResult<(Vec<TransformedRecUnit>, Vec<SinkRecUnit>)> {
        let Some(resolved) = self.get_match_set(wpl_meta) else {
            return Ok((Self::passthrough_units(input), Vec::new()));
        };
        if resolved.items().is_empty() {
            return Ok((Self::passthrough_units(input), Vec::new()));
        }

        let mut contexts = Vec::with_capacity(input.len());
        let mut records = Vec::with_capacity(input.len());
        for unit in input {
            let (event_id, meta, record_arc) = unit.into_parts();
            let record = Arc::try_unwrap(record_arc).unwrap_or_else(|arc| arc.as_ref().clone());
            let original_len = record.items.len();
            contexts.push((event_id, meta, original_len));
            records.push(record);
        }

        // item-major：按声明顺序依次执行，每个 item 产出全部输入对应的输出。
        let mut successes = Vec::new();
        let mut failures = Vec::new();
        for &item_idx in resolved.items() {
            let Some(item) = resolved.set().items().get(item_idx) else {
                continue;
            };
            let item_model = item.model();
            let item_name = item_model.name().to_string();
            let outputs = item_model.transform_batch_ref_async(&records, cache).await;
            for ((event_id, meta, original_len), output) in contexts.iter().zip(outputs) {
                if output.items.is_empty() {
                    let mut failed = output.clone();
                    Self::annotate_err(
                        &mut failed,
                        "oml_transform_empty",
                        wpl_meta,
                        self.conf.name(),
                        &item_name,
                        *original_len,
                        output.items.len(),
                    );
                    // 错误通道也是输出：失败记录同样要带实例级全局 tag。
                    if let Some(global_tags) = self.global_tags.as_ref() {
                        apply_global_tags(&mut failed, global_tags);
                    }
                    warn_data!("oml proc fail!{},{}", event_id, failed.to_string());
                    failures.push(SinkRecUnit::with_record(
                        *event_id,
                        meta.clone(),
                        Arc::new(failed),
                    ));
                } else {
                    info_edata!(*event_id, "oml proc suc! {}", meta);
                    successes.push(TransformedRecUnit::new(
                        *event_id,
                        ProcMeta::OmlName(item_name.clone()),
                        output,
                    ));
                }
            }
        }
        Ok((successes, failures))
    }

    fn passthrough_units(input: Vec<SinkRecUnit>) -> Vec<TransformedRecUnit> {
        input
            .into_iter()
            .map(|unit| {
                let (event_id, meta, record_arc) = unit.into_parts();
                let record = Arc::try_unwrap(record_arc).unwrap_or_else(|arc| arc.as_ref().clone());
                TransformedRecUnit::new(event_id, meta, record)
            })
            .collect()
    }

    // 为错误记录添加标准诊断字段
    fn annotate_err(
        rec: &mut DataRecord,
        kind: &str,
        rule: &ProcMeta,
        group: &str,
        mdl_name: &str,
        src_cnt: usize,
        out_cnt: usize,
    ) {
        use wp_model_core::model::DataField;
        rec.append(DataField::from_chars("__err_kind", kind));
        if let ProcMeta::WplName(r) = rule {
            rec.append(DataField::from_chars("__wpl_rule".to_string(), r.clone()));
        }
        rec.append(DataField::from_chars("__sink_group", group));
        if !mdl_name.is_empty() {
            rec.append(DataField::from_chars("__oml_model", mdl_name));
            rec.append(DataField::from_chars("__oml_item", mdl_name));
        }
        rec.append(DataField::from_int("__src_field_count", src_cnt as i64));
        rec.append(DataField::from_int("__out_field_count", out_cnt as i64));
        // 诊断详情（如已启用）
        if let Some(diag) = oml::core::diagnostics::take_summary() {
            rec.append(DataField::from_chars("__diag".to_string(), diag));
        }
        // 建议
        let hint = match kind {
            "oml_transform_empty" => {
                "OML 输出为空；请检查模型 rules 是否匹配当前 WPL 路径，以及 read/take 字段名是否存在"
            }
            "oml_transform_nochange" => {
                "OML 输出与输入一致；可能规则未生效或字段映射缺失，请核对字段与类型转换"
            }
            _ => "OML 转换失败",
        };
        rec.append(DataField::from_chars("__hint", hint));
    }

    // 核心 OML 流水线：返回每个 sink 的待发送记录
    pub(super) async fn oml_proc_batch_async(
        &mut self,
        batch: Vec<SinkRecUnit>,
        infra: &InfraSinkAgent,
        cache: &mut FieldQueryCache,
        rule: &ProcMeta,
    ) -> SinkResult<Vec<Vec<SinkRecUnit>>> {
        if batch.is_empty() {
            return Ok(vec![Vec::new(); self.sinks.len()]);
        }
        let has_oml = self
            .get_match_set(rule)
            .is_some_and(|resolved| !resolved.items().is_empty());
        if !has_oml && !self.has_conditions() {
            return Ok(self.emit_without_transform_batch(batch));
        }

        let (successes, failures) = self.run_oml_pipeline_vec_async(rule, batch, cache).await?;
        for bad in failures {
            let (pkg_id, _, bad_arc) = bad.into_parts();
            let record = Arc::try_unwrap(bad_arc).unwrap_or_else(|arc| arc.as_ref().clone());
            self.emit_oml_failure(pkg_id, infra, rule, record)?;
        }
        Ok(self.fanout_transformed_batch(successes))
    }

    fn emit_without_transform_batch(&mut self, entries: Vec<SinkRecUnit>) -> Vec<Vec<SinkRecUnit>> {
        let mut per_sink: Vec<Vec<SinkRecUnit>> = (0..self.sinks.len())
            .map(|_| self.unit_pool.take())
            .collect();
        for entry in entries {
            let (pkg_id, meta, base_arc) = entry.into_parts();
            for (idx, sink) in self.sinks.iter().enumerate() {
                let rec = if sink.pre_tags().is_empty() {
                    Arc::clone(&base_arc)
                } else {
                    let mut enriched = (*base_arc).clone();
                    Self::append_pre_tags(&mut enriched, sink.pre_tags());
                    // 同名时全局 tag 优先（快路径的 record 已在解析期盖过）。
                    self.resolve_tag_conflicts(&mut enriched, sink.pre_tags());
                    Arc::new(enriched)
                };
                per_sink[idx].push(SinkRecUnit::with_record(pkg_id, meta.clone(), rec));
            }
        }
        per_sink
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn fanout_transformed_batch(
        &mut self,
        entries: Vec<TransformedRecUnit>,
    ) -> Vec<Vec<SinkRecUnit>> {
        let mut per_sink: Vec<Vec<SinkRecUnit>> = (0..self.sinks.len())
            .map(|_| self.unit_pool.take())
            .collect();
        for entry in entries {
            let (pkg_id, meta, record) = entry.into_parts();
            self.push_transformed_record(pkg_id, meta, record, &mut per_sink);
        }
        per_sink
    }

    fn push_transformed_record(
        &self,
        pkg_id: PkgID,
        meta: ProcMeta,
        mut base: DataRecord,
        per_sink: &mut [Vec<SinkRecUnit>],
    ) {
        if per_sink.is_empty() {
            return;
        }
        // OML 变换会用模型输出重建 record，解析阶段盖上的字段（含全局 tag）
        // 在此全部丢失。这里在仍持有 owned record 时补盖一次，后续 fanout
        // 的 clone 会自然带上，无需额外拷贝；放在 cond 之前，保证
        // 无 OML 路径（解析期已盖）与有 OML 路径的条件路由行为一致。
        if let Some(global_tags) = self.global_tags.as_ref() {
            apply_global_tags(&mut base, global_tags);
        }
        let matches = self.evaluate_sink_matches(&base);
        let mut remaining = matches.iter().filter(|&&m| m).count();
        if remaining == 0 {
            return;
        }

        let mut base_slot = Some(base);
        for (idx, matched) in matches.into_iter().enumerate() {
            if !matched {
                continue;
            }
            let mut record = Self::acquire_record_for_target(&mut base_slot, remaining);
            if let Some(sink) = self.sinks.get(idx) {
                Self::append_pre_tags(&mut record, sink.pre_tags());
                self.resolve_tag_conflicts(&mut record, sink.pre_tags());
            }
            let unit = SinkRecUnit::with_record(pkg_id, meta.clone(), Arc::new(record));
            if let Some(slot) = per_sink.get_mut(idx) {
                slot.push(unit);
            }
            remaining -= 1;
        }
    }

    fn evaluate_sink_matches(&self, base: &DataRecord) -> Vec<bool> {
        self.sinks
            .iter()
            .map(|sink| {
                if let Some(cond) = sink.get_cond() {
                    let expected = *sink.conf().filter_expect();
                    evaluate_expression(cond, base) == expected
                } else {
                    true
                }
            })
            .collect()
    }

    fn acquire_record_for_target(
        base_slot: &mut Option<DataRecord>,
        remaining_targets: usize,
    ) -> DataRecord {
        if remaining_targets == 1 {
            base_slot.take().expect("base record already moved")
        } else {
            base_slot.as_ref().expect("base record missing").clone()
        }
    }

    /// 全局 tag 优先级最高：仅当 sink tags 与全局键冲突时，在追加后
    /// 再 replace 一次（避免无冲突场景下多余扫描与字段顺序变化）。
    pub(crate) fn resolve_tag_conflicts(&self, record: &mut DataRecord, pre_tags: &[DataField]) {
        let Some(global_tags) = self.global_tags.as_ref() else {
            return;
        };
        if pre_tags
            .iter()
            .any(|tag| global_tags.contains(tag.get_name()))
        {
            apply_global_tags(record, global_tags);
        }
    }

    pub(crate) fn append_pre_tags(record: &mut DataRecord, tags: &[DataField]) {
        if tags.is_empty() {
            return;
        }
        for tag in tags.iter().cloned() {
            record.append(tag);
        }
    }

    fn emit_oml_failure(
        &self,
        pkg_id: PkgID,
        infra: &InfraSinkAgent,
        rule: &ProcMeta,
        record: DataRecord,
    ) -> SinkResult<()> {
        warn_data!("pkg_id: {}, oml convert failed", pkg_id);
        infra
            .error()
            .end()
            .send_record(pkg_id, rule.clone(), Arc::new(record))
    }
}
