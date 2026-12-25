use std::mem;
use wp_stat::StatReq;

use crate::stat::metric_set::MetricSet;

#[derive(Clone, Default)]
pub struct RuntimeMetrics {
    pub slice: MetricSet,
    pub total: MetricSet,
}

impl RuntimeMetrics {
    pub fn sum_up(&mut self) {
        let mut slice_stat = MetricSet::default();
        mem::swap(&mut self.slice, &mut slice_stat);
        self.total.merge(slice_stat);
    }
    pub fn registry(&mut self, reqs: Vec<StatReq>) {
        self.slice.registry(reqs.clone());
        self.total.registry(reqs);
    }
}

#[cfg(test)]
mod test {

    use wp_stat::ReportVariant;

    use crate::stat::metric_collect::MetricCollectors;

    use crate::stat::runtime_metric::RuntimeMetrics;
    use wp_model_core::model::{DataField, DataRecord};
    use wp_stat::StatRecorder;
    use wp_stat::StatReq;
    use wp_stat::StatTarget;

    #[test]
    fn test_top_n_stat() -> anyhow::Result<()> {
        let mut main_stat = RuntimeMetrics::default();
        let p = StatReq::simple_test(StatTarget::All, vec!["value".to_string()], 10);
        let mut stat = MetricCollectors::new("/".to_string(), vec![p.clone()]);
        main_stat.registry(vec![p]);
        let x = DataRecord::from(vec![DataField::from_chars("value", "a")]);
        stat.record_task("/", Some(&x));
        //let snap = stat.swap_snap();
        for mut item in stat.items {
            main_stat
                .slice
                .merge_slice(ReportVariant::Stat(item.collect_stat()));
        }
        let tdc = main_stat.slice.conv_to_tdc();
        for i in &tdc {
            println!("{}", i);
        }
        let result = &tdc[0];
        assert_eq!(
            result.get_field_owned("value"),
            Some(DataField::from_chars("value", "a"))
        );
        Ok(())
    }

    fn pick_report(count: usize) -> ReportVariant {
        let mut collector = wp_stat::StatCollector::new(
            "tcp_1".into(),
            StatReq {
                stage: wp_stat::StatStage::Pick,
                name: "pick_stat".into(),
                target: StatTarget::All,
                collect: vec!["source_type".into()],
                max: 8,
            },
        );
        collector.record_task_n("tcp_1", wp_stat::DataDim::from("tcp"), count);
        ReportVariant::Stat(collector.collect_stat())
    }

    fn receive_values(metrics: &RuntimeMetrics, time_ms: i64) -> Vec<i64> {
        metrics
            .total
            .monitor_records(time_ms)
            .into_iter()
            .filter(|row| {
                row.get_field_owned("__name__")
                    == Some(DataField::from_chars("__name__", "wparse_receive_data"))
            })
            .map(|row| {
                row.get2("values")
                    .and_then(|field| field.get_value().to_string().parse().ok())
                    .unwrap_or(-1)
            })
            .collect()
    }

    #[test]
    fn total_merge_accumulates_pick_counts_across_windows() {
        let mut metrics = RuntimeMetrics::default();
        metrics.slice.merge_slice(pick_report(3));
        metrics.sum_up();
        assert_eq!(receive_values(&metrics, 1), vec![3]);

        metrics.slice.merge_slice(pick_report(2));
        metrics.sum_up();
        assert_eq!(receive_values(&metrics, 2), vec![5]);
    }

    #[test]
    fn idle_sum_up_keeps_last_cumulative_pick_series() {
        let mut metrics = RuntimeMetrics::default();
        metrics.slice.merge_slice(pick_report(4));
        metrics.sum_up();

        metrics.sum_up();
        let rows = metrics.total.monitor_records(99);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].get_field_owned("values"),
            Some(DataField::from_int("values", 4))
        );
        assert_eq!(
            rows[0].get_field_owned("ts"),
            Some(DataField::from_int("ts", 99))
        );
        assert_eq!(
            rows[0].get_field_owned("source_type"),
            Some(DataField::from_chars("source_type", "tcp"))
        );
        assert_eq!(
            rows[0].get_field_owned("source_name"),
            Some(DataField::from_chars("source_name", "tcp_1"))
        );
    }

    /*
    #[test]
    fn test_stat() -> anyhow::Result<()> {
        let mut stat = wparseMainStat::default();
        let mut x = ParseSlices::new(StatStage::Parse, "!!sys".to_string());
        x.stat.rec_in();
        x.stat.rec_in();
        x.stat.rec_suc();
        stat.slice.merge_slice(StatSlices::Parse(x));

        let code = "$name == chars(!!sys) && $hav_rate > float(90.0)";
        let (_, cond) = overall_express(code).with_origin(code)?;
        let action = Action::new(
            cond,
            NotifyLevel::Error,
            "prompt test".to_string(),
            vec![UseCase::ParsEndSum],
        );
        let mut tdc = stat.slice.conv_to_tdc();
        let real = &mut tdc[1];
        println!("{}", real);
        assert_eq!(
            action.alarm_proc(UseCase::ParsEndSum, real).level(),
            NotifyLevel::Error
        );
        Ok(())
    }
     */
}
