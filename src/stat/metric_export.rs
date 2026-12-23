use std::sync::OnceLock;

use wp_model_core::model::{DataField, DataRecord};
use wp_stat::{StatReport, StatStage};

static PID: OnceLock<String> = OnceLock::new();

fn monitor_instance() -> &'static str {
    PID.get_or_init(|| std::process::id().to_string())
}

/// 将统计窗口转成 monitor 指标记录。
pub(crate) fn monitor_metric_records(units: &[StatReport], time_ms: i64) -> Vec<DataRecord> {
    let pid = monitor_instance();
    let mut records = Vec::new();
    for report in units {
        let req = report.get_req();
        for row in report.get_data() {
            let Some((metric_name, count)) =
                monitor_metric(report, row.stat.total, row.stat.success)
            else {
                warn_mtrc!(
                    "skip undefined monitor metric: stage={} name={}",
                    req.stage,
                    req.name
                );
                continue;
            };
            let target = row.target().or(report.target_identity());
            if target.is_some_and(|value| value.ends_with("@recv")) {
                continue;
            }
            let mut record = DataRecord::default();
            record.append(DataField::from_chars("__name__", metric_name));
            record.append(DataField::from_int("values", count as i64));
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

fn monitor_metric(
    report: &StatReport,
    total: usize,
    success: usize,
) -> Option<(&'static str, usize)> {
    let req = report.get_req();
    let runtime = report.target_identity() == Some("__runtime");
    match (&req.stage, req.name.as_str()) {
        (StatStage::Sink, _) if runtime => Some(("wparse_runtime_total", total)),
        (StatStage::Pick, "pick_stat") => Some(("wparse_receive_data", total)),
        (StatStage::Parse, "parse_stat") => Some(("wparse_parse_all", total)),
        (StatStage::Sink, "sink_stat") => Some(("wparse_send_to_sink", success)),
        (StatStage::Sink, "sink_dropped_total") => Some(("wparse_sink_dropped_total", total)),
        (StatStage::Privacy, "oml_privacy_handled_total") => {
            Some(("oml_privacy_handled_total", total))
        }
        (StatStage::Privacy, "oml_privacy_fragments_total") => {
            Some(("oml_privacy_fragments_total", total))
        }
        _ => None,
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
