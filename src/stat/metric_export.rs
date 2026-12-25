use std::sync::OnceLock;

use wp_model_core::model::{DataField, DataRecord};
use wp_stat::wrapping_i64_counter_value;
use wp_stat::{StatReport, StatStage};

static PID: OnceLock<String> = OnceLock::new();

fn monitor_instance() -> &'static str {
    PID.get_or_init(|| std::process::id().to_string())
}

/// 将累计统计转成 monitor 指标记录。整批共用毫秒时间。
pub(crate) fn monitor_metric_records(units: &[StatReport], time_ms: i64) -> Vec<DataRecord> {
    let pid = monitor_instance();
    let mut records = Vec::new();
    for report in units {
        let req = report.get_req();
        if req.name.is_empty() {
            continue;
        }
        for row in report.get_data() {
            let (metric_name, count) = monitor_metric(report, row.stat.total, row.stat.success);
            let target = row.target().or(report.target_identity());
            if target.is_some_and(|value| value.ends_with("@recv")) {
                continue;
            }
            let mut record = DataRecord::default();
            record.append(DataField::from_chars("__name__", metric_name));
            record.append(DataField::from_int(
                "values",
                wrapping_i64_counter_value(count),
            ));
            record.append(DataField::from_int("ts", time_ms));
            record.append(DataField::from_chars("instance", pid));
            append_metric_labels(
                &mut record,
                report,
                row.get_value().to_tdc(&req.collect),
                target,
            );
            records.push(record);
        }
    }
    records
}

fn monitor_metric(report: &StatReport, total: u64, success: u64) -> (&str, u64) {
    let req = report.get_req();
    let runtime = report.target_identity() == Some("__runtime");
    match (&req.stage, req.name.as_str()) {
        (StatStage::Sink, _) if runtime => ("wparse_runtime_total", total),
        (StatStage::Pick, "pick_stat") => ("wparse_receive_data", total),
        (StatStage::Parse, "parse_stat") => ("wparse_parse_all", total),
        (StatStage::Parse, "kdb_reload") => ("kdb_reload", total),
        (StatStage::Parse, "kdb_cache") => ("kdb_cache", total),
        (StatStage::Parse, "kdb_query") => ("kdb_query", total),
        (StatStage::Parse, "kdb_query_latency_bucket") => ("kdb_query_latency_bucket", total),
        (StatStage::Sink, "sink_stat") => ("wparse_send_to_sink", success),
        (StatStage::Sink, "sink_dropped_total") => ("wparse_sink_dropped_total", total),
        (StatStage::Privacy, "oml_privacy_handled_total") => ("oml_privacy_handled_total", total),
        (StatStage::Privacy, "oml_privacy_fragments_total") => {
            ("oml_privacy_fragments_total", total)
        }
        // 自定义统计键沿用配置名导出，通用计数使用 total。
        _ => (req.name.as_str(), total),
    }
}

fn append_metric_labels(
    record: &mut DataRecord,
    report: &StatReport,
    collected: Vec<DataField>,
    target: Option<&str>,
) {
    let mut access_ip = None;
    for field in collected {
        if field.get_name() == "wp_access_ip" {
            let value = field.get_value().to_string();
            if !value.is_empty() {
                access_ip = Some(value);
            }
        }
        if record.field(field.get_name()).is_none() {
            record.append(field);
        }
    }

    let req = report.get_req();
    let target = target.filter(|value| !value.is_empty() && *value != "*");
    match (&req.stage, req.name.as_str()) {
        (StatStage::Pick, "pick_stat") => {
            if record.field("source_name").is_none()
                && let Some(value) = access_ip.as_deref().or(target)
            {
                record.append(DataField::from_chars("source_name", value));
            }
        }
        (StatStage::Sink, "sink_dropped_total") => {
            if record.field("sink_name").is_none()
                && let Some(target) = target
            {
                record.append(DataField::from_chars("sink_name", target));
            }
        }
        (StatStage::Sink, _) if report.target_identity() == Some("__runtime") => {
            if record.field("sink_name").is_none()
                && let Some(target) = target
            {
                record.append(DataField::from_chars("sink_name", target));
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wp_stat::{DataDim, StatCollector, StatRecorder, StatReq, StatTarget};

    fn report_with_name(name: &str) -> StatReport {
        let mut collector = StatCollector::new(
            "worker".to_string(),
            StatReq {
                stage: StatStage::Parse,
                name: name.to_string(),
                target: StatTarget::All,
                collect: Vec::new(),
                max: 8,
            },
        );
        collector.record_task("worker", DataDim::from("sample"));
        collector.collect_stat()
    }

    #[test]
    fn empty_metric_name_is_skipped_without_output() {
        let report = report_with_name("");

        assert!(monitor_metric_records(&[report], 1).is_empty());
    }

    #[test]
    fn knowledge_and_custom_metric_names_are_exported() {
        for name in [
            "kdb_reload",
            "kdb_cache",
            "kdb_query",
            "kdb_query_latency_bucket",
            "custom_metric",
        ] {
            let report = report_with_name(name);
            let records = monitor_metric_records(&[report], 1);

            assert_eq!(records.len(), 1, "metric {name} should be exported");
            assert_eq!(
                records[0].get_field_owned("__name__"),
                Some(DataField::from_chars("__name__", name))
            );
            assert_eq!(
                records[0].get_field_owned("values"),
                Some(DataField::from_int("values", 1))
            );
        }
    }

    #[test]
    fn monitor_values_wrap_to_zero_after_i64_max() {
        assert_eq!(wrapping_i64_counter_value(i64::MAX as u64), i64::MAX);
        assert_eq!(wrapping_i64_counter_value(i64::MAX as u64 + 1), 0);
    }
}
