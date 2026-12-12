use crate::core::prelude::*;
use crate::language::{
    PIPE_TIME_FROM_TS, PIPE_TIME_FROM_TS_MS, PIPE_TIME_FROM_TS_US, PIPE_TIME_TO_TS,
    PIPE_TIME_TO_TS_MS, PIPE_TIME_TO_TS_US, PIPE_TIME_TO_TS_ZONE, TimeFromTs, TimeFromTsMs,
    TimeFromTsUs, TimeStampUnit, TimeToTs, TimeToTsMs, TimeToTsUs, TimeToTsZone,
};
use chrono::{DateTime, FixedOffset, TimeZone, Utc};
use wp_model_core::model::{DataField, DateTimeValue, Value};

/// 秒/时换算
const SECS_PER_HOUR: i32 = 3600;

/// 构造时区偏移。zone 超出 FixedOffset 范围（整点 ±23h，含 i32 乘法溢出）时告警并返回 `None` → 调用方透传
fn zone_offset(zone_hours: i32, fun: &str) -> Option<FixedOffset> {
    match FixedOffset::east_opt(zone_hours.saturating_mul(SECS_PER_HOUR)) {
        Some(tz) => Some(tz),
        None => {
            warn_rule!(
                "{}: invalid zone {} (超出 FixedOffset 范围，按透传处理)",
                fun,
                zone_hours
            );
            None
        }
    }
}

/// 时间 → 时间戳。输入非 time 或 zone 无效时返回 `None`（调用方透传）。
///
/// 偏移优先级：数据自带的 offset > 调用方给的 zone（默认东 8 区）。
/// 只有 naive 值（来源未声明偏移）才会用 zone 参数解释。
fn time_to_ts_value(
    in_val: &DataField,
    zone: Option<i32>,
    fun: &str,
    conv: impl Fn(&DateTime<FixedOffset>) -> i64,
) -> Option<DataField> {
    let Value::Time(x) = in_val.get_value() else {
        return None;
    };
    let tz = match x.offset() {
        Some(offset) => offset,
        None => zone_offset(zone.unwrap_or(8), fun)?,
    };
    let local = tz.from_local_datetime(&x.naive()).single()?;
    Some(DataField::from_int(
        in_val.get_name().to_string(),
        conv(&local),
    ))
}

/// 时间戳 → 时间。输入非 digit、时间戳越界或 zone 无效时返回 `None`（调用方透传）
fn ts_to_time_value(
    in_val: &DataField,
    zone: Option<i32>,
    fun: &str,
    conv: impl Fn(i64) -> Option<DateTime<Utc>>,
) -> Option<DataField> {
    let Value::Int(x) = in_val.get_value() else {
        return None;
    };
    let dt = match conv(*x) {
        Some(dt) => dt,
        None => {
            warn_rule!("{}: timestamp {} 超出可表示范围，按透传处理", fun, x);
            return None;
        }
    };
    let tz = zone_offset(zone.unwrap_or(8), fun)?;
    let local = dt.with_timezone(&tz).naive_local();
    // 时间戳本身就是一个确定的瞬间，还原出的墙钟自带该偏移
    Some(DataField::from_time(
        in_val.get_name().to_string(),
        DateTimeValue::with_offset(local, tz),
    ))
}

/// `Time::to_ts([zone])`：时间 → 秒时间戳（zone 默认东8区）
impl ValueProcessor for TimeToTs {
    fn value_cacu(&self, in_val: DataField) -> DataField {
        time_to_ts_value(&in_val, self.zone, PIPE_TIME_TO_TS, |l| l.timestamp()).unwrap_or(in_val)
    }
}
impl ValueProcessor for TimeToTsMs {
    fn value_cacu(&self, in_val: DataField) -> DataField {
        time_to_ts_value(&in_val, self.zone, PIPE_TIME_TO_TS_MS, |l| {
            l.timestamp_millis()
        })
        .unwrap_or(in_val)
    }
}
impl ValueProcessor for TimeToTsUs {
    fn value_cacu(&self, in_val: DataField) -> DataField {
        time_to_ts_value(&in_val, self.zone, PIPE_TIME_TO_TS_US, |l| {
            l.timestamp_micros()
        })
        .unwrap_or(in_val)
    }
}
impl ValueProcessor for TimeToTsZone {
    fn value_cacu(&self, in_val: DataField) -> DataField {
        let conv: fn(&DateTime<FixedOffset>) -> i64 = match self.unit {
            TimeStampUnit::MS => |l| l.timestamp_millis(),
            TimeStampUnit::US => |l| l.timestamp_micros(),
            TimeStampUnit::SS => |l| l.timestamp(),
        };
        time_to_ts_value(&in_val, Some(self.zone), PIPE_TIME_TO_TS_ZONE, conv).unwrap_or(in_val)
    }
}

/// `Time::from_ts([zone])`：秒时间戳 → 时间（zone 默认东8区）
impl ValueProcessor for TimeFromTs {
    fn value_cacu(&self, in_val: DataField) -> DataField {
        ts_to_time_value(&in_val, self.zone, PIPE_TIME_FROM_TS, |x| {
            DateTime::from_timestamp(x, 0)
        })
        .unwrap_or(in_val)
    }
}
impl ValueProcessor for TimeFromTsMs {
    fn value_cacu(&self, in_val: DataField) -> DataField {
        ts_to_time_value(&in_val, self.zone, PIPE_TIME_FROM_TS_MS, |x| {
            DateTime::from_timestamp_millis(x)
        })
        .unwrap_or(in_val)
    }
}
impl ValueProcessor for TimeFromTsUs {
    fn value_cacu(&self, in_val: DataField) -> DataField {
        ts_to_time_value(&in_val, self.zone, PIPE_TIME_FROM_TS_US, |x| {
            DateTime::from_timestamp_micros(x)
        })
        .unwrap_or(in_val)
    }
}

#[cfg(test)]
mod tests {
    use crate::core::AsyncDataTransformer;
    use crate::parser::oml_parse_raw;
    use orion_error::dev::testing::TestAssert;
    use wp_knowledge::cache::FieldQueryCache;
    use wp_model_core::model::{DataField, DataRecord, FieldStorage};

    fn time_value(naive: chrono::NaiveDateTime, zone_hours: i32) -> wp_model_core::model::Value {
        wp_model_core::model::Value::Time(wp_model_core::model::DateTimeValue::with_offset(
            naive,
            chrono::FixedOffset::east_opt(zone_hours * 3600).unwrap(),
        ))
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_pipe_time() {
        let cache = &mut FieldQueryCache::default();
        let data = vec![FieldStorage::from_owned(DataField::from_chars(
            "A1", "<html>",
        ))];
        let src = DataRecord::from(data);

        let mut conf = r#"
        name : test
        ---
        Y  =  time(2000-10-10 0:0:0);
        X  =  pipe  read(Y) | Time::to_ts ;
        Z  =  pipe  read(Y) | Time::to_ts_ms ;
        U  =  pipe  read(Y) | Time::to_ts_us ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        //let expect = TDOEnum::from_int("X".to_string(), 971136000);
        let expect = DataField::from_int("X".to_string(), 971107200);
        assert_eq!(target.field("X").map(|s| s.as_field()), Some(&expect));
        let expect = DataField::from_int("Z".to_string(), 971107200000);
        assert_eq!(target.field("Z").map(|s| s.as_field()), Some(&expect));

        let expect = DataField::from_int("U".to_string(), 971107200000000);
        assert_eq!(target.field("U").map(|s| s.as_field()), Some(&expect));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_from_ts_ms_utc() {
        let cache = &mut FieldQueryCache::default();
        // 1739000000000 ms = 2025-02-07 18:13:20 UTC
        let data = vec![FieldStorage::from_owned(DataField::from_int(
            "ts_ms",
            1739000000000,
        ))];
        let src = DataRecord::from(data);

        let mut conf = r#"
        name : test
        ---
        X  =  pipe read(ts_ms) | Time::from_ts_ms(0) ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(1739000000000)
            .unwrap()
            .naive_utc();
        let out = target.field("X").expect("X field").as_field();
        assert_eq!(out.get_value(), &time_value(expect, 0));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_from_ts_ms_with_zone() {
        let cache = &mut FieldQueryCache::default();
        // 东 8 区：0 ms → 1970-01-01 08:00:00
        let data = vec![FieldStorage::from_owned(DataField::from_int("ts_ms", 0))];
        let src = DataRecord::from(data);

        let mut conf = r#"
        name : test
        ---
        X  =  pipe read(ts_ms) | Time::from_ts_ms(8) ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(0)
            .unwrap()
            .with_timezone(&chrono::FixedOffset::east_opt(8 * 3600).unwrap())
            .naive_local();
        let out = target.field("X").expect("X field").as_field();
        assert_eq!(out.get_value(), &time_value(expect, 8));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_to_ts_ms_with_zone() {
        let cache = &mut FieldQueryCache::default();
        // to_ts_ms(0)：本地时间按 UTC 解释，2000-10-10 00:00:00 → 971136000000
        let src = DataRecord::from(vec![FieldStorage::from_owned(DataField::from_chars(
            "A1", "<html>",
        ))]);
        let mut conf = r#"
        name : test
        ---
        Y  =  time(2000-10-10 0:0:0);
        Z  =  pipe  read(Y) | Time::to_ts_ms(0) ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = DataField::from_int("Z".to_string(), 971136000000);
        assert_eq!(target.field("Z").map(|s| s.as_field()), Some(&expect));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_ts_ms_roundtrip_default_zone() {
        let cache = &mut FieldQueryCache::default();
        // 默认东 8 区往返互逆：from_ts_ms → to_ts_ms 复原原时间戳
        let data = vec![FieldStorage::from_owned(DataField::from_int(
            "ts_ms",
            1739000000000,
        ))];
        let src = DataRecord::from(data);

        let mut conf = r#"
        name : test
        ---
        X  =  pipe read(ts_ms) | Time::from_ts_ms ;
        Y  =  pipe read(X) | Time::to_ts_ms ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = DataField::from_int("Y".to_string(), 1739000000000);
        assert_eq!(target.field("Y").map(|s| s.as_field()), Some(&expect));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_ts_ms_roundtrip_utc_zone() {
        let cache = &mut FieldQueryCache::default();
        // 显式 UTC 往返互逆：from_ts_ms(0) → to_ts_ms(0) 复原原时间戳
        let data = vec![FieldStorage::from_owned(DataField::from_int(
            "ts_ms",
            1739000000000,
        ))];
        let src = DataRecord::from(data);

        let mut conf = r#"
        name : test
        ---
        X  =  pipe read(ts_ms) | Time::from_ts_ms(0) ;
        Y  =  pipe read(X) | Time::to_ts_ms(0) ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = DataField::from_int("Y".to_string(), 1739000000000);
        assert_eq!(target.field("Y").map(|s| s.as_field()), Some(&expect));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_from_ts_ms_default_zone() {
        let cache = &mut FieldQueryCache::default();
        // 无参 from_ts_ms 默认东8区：0 ms → 1970-01-01 08:00:00
        let data = vec![FieldStorage::from_owned(DataField::from_int("ts_ms", 0))];
        let src = DataRecord::from(data);

        let mut conf = r#"
        name : test
        ---
        X  =  pipe read(ts_ms) | Time::from_ts_ms ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(0)
            .unwrap()
            .with_timezone(&chrono::FixedOffset::east_opt(8 * 3600).unwrap())
            .naive_local();
        let out = target.field("X").expect("X field").as_field();
        assert_eq!(out.get_value(), &time_value(expect, 8));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_from_ts_ms_negative_zone() {
        let cache = &mut FieldQueryCache::default();
        // 西5区：0 ms → 1969-12-31 19:00:00
        let data = vec![FieldStorage::from_owned(DataField::from_int("ts_ms", 0))];
        let src = DataRecord::from(data);

        let mut conf = r#"
        name : test
        ---
        X  =  pipe read(ts_ms) | Time::from_ts_ms(-5) ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(0)
            .unwrap()
            .with_timezone(&chrono::FixedOffset::east_opt(-5 * 3600).unwrap())
            .naive_local();
        let out = target.field("X").expect("X field").as_field();
        assert_eq!(out.get_value(), &time_value(expect, -5));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_to_ts_ms_negative_zone() {
        let cache = &mut FieldQueryCache::default();
        // to_ts_ms(-5)：本地时间按 UTC-5 解释，2000-10-10 00:00:00 → 971154000000
        let src = DataRecord::from(vec![FieldStorage::from_owned(DataField::from_chars(
            "A1", "<html>",
        ))]);
        let mut conf = r#"
        name : test
        ---
        Y  =  time(2000-10-10 0:0:0);
        Z  =  pipe  read(Y) | Time::to_ts_ms(-5) ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = DataField::from_int("Z".to_string(), 971154000000);
        assert_eq!(target.field("Z").map(|s| s.as_field()), Some(&expect));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_from_ts_ms_pass_through_non_digit() {
        let cache = &mut FieldQueryCache::default();
        // 非 digit 输入原样透传
        let data = vec![FieldStorage::from_owned(DataField::from_chars("x", "abc"))];
        let src = DataRecord::from(data);

        let mut conf = r#"
        name : test
        ---
        X  =  pipe read(x) | Time::from_ts_ms(0) ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = DataField::from_chars("X", "abc");
        assert_eq!(target.field("X").map(|s| s.as_field()), Some(&expect));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_to_ts_ms_pass_through_non_time() {
        let cache = &mut FieldQueryCache::default();
        // 非 time 输入原样透传
        let data = vec![FieldStorage::from_owned(DataField::from_int("x", 123))];
        let src = DataRecord::from(data);

        let mut conf = r#"
        name : test
        ---
        X  =  pipe read(x) | Time::to_ts_ms ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = DataField::from_int("X", 123);
        assert_eq!(target.field("X").map(|s| s.as_field()), Some(&expect));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_from_ts_ms_invalid_timestamp_pass_through() {
        let cache = &mut FieldQueryCache::default();
        // 超出 chrono 可表示范围的时间戳原样透传
        let data = vec![FieldStorage::from_owned(DataField::from_int(
            "ts_ms",
            i64::MAX,
        ))];
        let src = DataRecord::from(data);

        let mut conf = r#"
        name : test
        ---
        X  =  pipe read(ts_ms) | Time::from_ts_ms(0) ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = DataField::from_int("X", i64::MAX);
        assert_eq!(target.field("X").map(|s| s.as_field()), Some(&expect));
    }

    #[test]
    fn test_zone_offset_range_defense() {
        // 防御层：parse_zone 已在解析期拦截范围外；此处直接验证 zone_offset 兜底
        //（含 i32 乘法溢出的 saturating_mul，确保不 panic）
        assert!(super::zone_offset(23, "Time::to_ts_ms").is_some());
        assert!(super::zone_offset(-23, "Time::from_ts_ms").is_some());
        assert!(super::zone_offset(24, "Time::to_ts_ms").is_none());
        assert!(super::zone_offset(-24, "Time::from_ts_ms").is_none());
        assert!(super::zone_offset(i32::MAX, "Time::to_ts_ms").is_none());
        assert!(super::zone_offset(i32::MIN, "Time::from_ts_ms").is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_from_ts_utc() {
        let cache = &mut FieldQueryCache::default();
        // from_ts(0)：971136000 秒 → 2000-10-10 00:00:00 UTC
        let data = vec![FieldStorage::from_owned(DataField::from_int(
            "ts", 971136000,
        ))];
        let src = DataRecord::from(data);

        let mut conf = r#"
        name : test
        ---
        X  =  pipe read(ts) | Time::from_ts(0) ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = chrono::DateTime::<chrono::Utc>::from_timestamp(971136000, 0)
            .unwrap()
            .naive_utc();
        let out = target.field("X").expect("X field").as_field();
        assert_eq!(out.get_value(), &time_value(expect, 0));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_from_ts_us_utc() {
        let cache = &mut FieldQueryCache::default();
        // from_ts_us(0)：971136000000000 微秒 → 2000-10-10 00:00:00 UTC
        let data = vec![FieldStorage::from_owned(DataField::from_int(
            "ts_us",
            971136000000000,
        ))];
        let src = DataRecord::from(data);

        let mut conf = r#"
        name : test
        ---
        X  =  pipe read(ts_us) | Time::from_ts_us(0) ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = chrono::DateTime::<chrono::Utc>::from_timestamp_micros(971136000000000)
            .unwrap()
            .naive_utc();
        let out = target.field("X").expect("X field").as_field();
        assert_eq!(out.get_value(), &time_value(expect, 0));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_ts_roundtrip_default_zone() {
        let cache = &mut FieldQueryCache::default();
        // from_ts → to_ts 默认东8往返互逆，复原原秒时间戳
        let data = vec![FieldStorage::from_owned(DataField::from_int(
            "ts", 1739000000,
        ))];
        let src = DataRecord::from(data);

        let mut conf = r#"
        name : test
        ---
        X  =  pipe read(ts) | Time::from_ts ;
        Y  =  pipe read(X) | Time::to_ts ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = DataField::from_int("Y".to_string(), 1739000000);
        assert_eq!(target.field("Y").map(|s| s.as_field()), Some(&expect));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_ts_us_roundtrip_utc_zone() {
        let cache = &mut FieldQueryCache::default();
        // from_ts_us(0) → to_ts_us(0) 显式 UTC 往返互逆，复原原微秒时间戳
        let data = vec![FieldStorage::from_owned(DataField::from_int(
            "ts_us",
            1739000000000000,
        ))];
        let src = DataRecord::from(data);

        let mut conf = r#"
        name : test
        ---
        X  =  pipe read(ts_us) | Time::from_ts_us(0) ;
        Y  =  pipe read(X) | Time::to_ts_us(0) ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = DataField::from_int("Y".to_string(), 1739000000000000);
        assert_eq!(target.field("Y").map(|s| s.as_field()), Some(&expect));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_from_ts_pass_through_non_digit() {
        let cache = &mut FieldQueryCache::default();
        // 非 digit 输入原样透传
        let data = vec![FieldStorage::from_owned(DataField::from_chars("x", "abc"))];
        let src = DataRecord::from(data);

        let mut conf = r#"
        name : test
        ---
        X  =  pipe read(x) | Time::from_ts(0) ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = DataField::from_chars("X", "abc");
        assert_eq!(target.field("X").map(|s| s.as_field()), Some(&expect));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_from_ts_us_invalid_timestamp_pass_through() {
        let cache = &mut FieldQueryCache::default();
        // 超出 chrono 可表示范围的微秒时间戳原样透传
        let data = vec![FieldStorage::from_owned(DataField::from_int(
            "ts_us",
            i64::MAX,
        ))];
        let src = DataRecord::from(data);

        let mut conf = r#"
        name : test
        ---
        X  =  pipe read(ts_us) | Time::from_ts_us(0) ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = DataField::from_int("X", i64::MAX);
        assert_eq!(target.field("X").map(|s| s.as_field()), Some(&expect));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_to_ts_with_zone() {
        let cache = &mut FieldQueryCache::default();
        // to_ts(0)：本地时间按 UTC 解释，2000-10-10 00:00:00 → 971136000（秒）
        let src = DataRecord::from(vec![FieldStorage::from_owned(DataField::from_chars(
            "A1", "<html>",
        ))]);
        let mut conf = r#"
        name : test
        ---
        Y  =  time(2000-10-10 0:0:0);
        Z  =  pipe  read(Y) | Time::to_ts(0) ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = DataField::from_int("Z".to_string(), 971136000);
        assert_eq!(target.field("Z").map(|s| s.as_field()), Some(&expect));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_to_ts_us_with_zone() {
        let cache = &mut FieldQueryCache::default();
        // to_ts_us(0)：本地时间按 UTC 解释，2000-10-10 00:00:00 → 971136000000000（微秒）
        let src = DataRecord::from(vec![FieldStorage::from_owned(DataField::from_chars(
            "A1", "<html>",
        ))]);
        let mut conf = r#"
        name : test
        ---
        Y  =  time(2000-10-10 0:0:0);
        Z  =  pipe  read(Y) | Time::to_ts_us(0) ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = DataField::from_int("Z".to_string(), 971136000000000);
        assert_eq!(target.field("Z").map(|s| s.as_field()), Some(&expect));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_to_ts_negative_zone() {
        let cache = &mut FieldQueryCache::default();
        // to_ts(-5)：本地时间按 UTC-5 解释，2000-10-10 00:00:00 → 971154000（秒）
        let src = DataRecord::from(vec![FieldStorage::from_owned(DataField::from_chars(
            "A1", "<html>",
        ))]);
        let mut conf = r#"
        name : test
        ---
        Y  =  time(2000-10-10 0:0:0);
        Z  =  pipe  read(Y) | Time::to_ts(-5) ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = DataField::from_int("Z".to_string(), 971154000);
        assert_eq!(target.field("Z").map(|s| s.as_field()), Some(&expect));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_from_ts_out_of_range_zone_rejected() {
        // 方案 A：|zone| > 24 在解析期即报错（不再运行时透传）
        let mut conf = r#"
        name : test
        ---
        X  =  pipe read(ts) | Time::from_ts(999) ;
         "#;
        let model = oml_parse_raw(&mut conf).await;
        assert!(model.is_err(), "from_ts(999) 超 ±24h 应在解析期被拒绝");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_from_ts_ms_negative() {
        let cache = &mut FieldQueryCache::default();
        // 负毫秒时间戳（1970 前）：-1000 ms → 1969-12-31 23:59:59.000 UTC
        let data = vec![FieldStorage::from_owned(DataField::from_int(
            "ts_ms", -1000,
        ))];
        let src = DataRecord::from(data);

        let mut conf = r#"
        name : test
        ---
        X  =  pipe read(ts_ms) | Time::from_ts_ms(0) ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(-1000)
            .unwrap()
            .naive_utc();
        let out = target.field("X").expect("X field").as_field();
        assert_eq!(out.get_value(), &time_value(expect, 0));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_from_ts_negative() {
        let cache = &mut FieldQueryCache::default();
        // 负秒时间戳（1970 前）：-1 s → 1969-12-31 23:59:59 UTC
        let data = vec![FieldStorage::from_owned(DataField::from_int("ts", -1))];
        let src = DataRecord::from(data);

        let mut conf = r#"
        name : test
        ---
        X  =  pipe read(ts) | Time::from_ts(0) ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = chrono::DateTime::<chrono::Utc>::from_timestamp(-1, 0)
            .unwrap()
            .naive_utc();
        let out = target.field("X").expect("X field").as_field();
        assert_eq!(out.get_value(), &time_value(expect, 0));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_from_ts_us_negative() {
        let cache = &mut FieldQueryCache::default();
        // 负微秒时间戳（1970 前）：-1000000 us → 1969-12-31 23:59:59.000000 UTC
        let data = vec![FieldStorage::from_owned(DataField::from_int(
            "ts_us", -1000000,
        ))];
        let src = DataRecord::from(data);

        let mut conf = r#"
        name : test
        ---
        X  =  pipe read(ts_us) | Time::from_ts_us(0) ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = chrono::DateTime::<chrono::Utc>::from_timestamp_micros(-1000000)
            .unwrap()
            .naive_utc();
        let out = target.field("X").expect("X field").as_field();
        assert_eq!(out.get_value(), &time_value(expect, 0));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_ts_ms_roundtrip_negative() {
        let cache = &mut FieldQueryCache::default();
        // 负时间戳（1970 前）默认东8往返互逆
        let data = vec![FieldStorage::from_owned(DataField::from_int(
            "ts_ms", -1000,
        ))];
        let src = DataRecord::from(data);

        let mut conf = r#"
        name : test
        ---
        X  =  pipe read(ts_ms) | Time::from_ts_ms ;
        Y  =  pipe read(X) | Time::to_ts_ms ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = DataField::from_int("Y".to_string(), -1000);
        assert_eq!(target.field("Y").map(|s| s.as_field()), Some(&expect));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_ts_cross_zone_stays_inverse() {
        let cache = &mut FieldQueryCache::default();
        // from_ts_ms(8) 产出的值自带 +08:00 偏移，再 to_ts_ms(0) 仍复原原时间戳
        // （偏移属于数据，不再被 zone 参数覆盖）
        let data = vec![FieldStorage::from_owned(DataField::from_int(
            "ts_ms",
            1739000000000,
        ))];
        let src = DataRecord::from(data);

        let mut conf = r#"
        name : test
        ---
        X  =  pipe read(ts_ms) | Time::from_ts_ms(8) ;
        Y  =  pipe read(X) | Time::to_ts_ms(0) ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = DataField::from_int("Y".to_string(), 1739000000000);
        assert_eq!(target.field("Y").map(|s| s.as_field()), Some(&expect));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_time_from_ts_zone_is_recorded() {
        let cache = &mut FieldQueryCache::default();
        // from_ts_ms(-5) 的墙钟带 -05:00，to_ts_ms 不再需要调用方重复给 zone
        let data = vec![FieldStorage::from_owned(DataField::from_int(
            "ts_ms",
            1739000000000,
        ))];
        let src = DataRecord::from(data);

        let mut conf = r#"
        name : test
        ---
        X  =  pipe read(ts_ms) | Time::from_ts_ms(-5) ;
        Y  =  pipe read(X) | Time::to_ts_ms ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();
        let target = model.transform_async(src, cache).await;
        let expect = DataField::from_int("Y".to_string(), 1739000000000);
        assert_eq!(target.field("Y").map(|s| s.as_field()), Some(&expect));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_to_ts_prefers_data_offset_issue_383() {
        use chrono::{FixedOffset, NaiveDate};
        use wp_model_core::model::{DateTimeValue, Value};

        // issue #383：同一墙钟、两种合法偏移，经 time/clf 解析后必须得到相差 8 小时的时间戳
        let cache = &mut FieldQueryCache::default();
        let mut conf = r#"
        name : test
        ---
        occur_time = pipe read(log_time) | Time::to_ts_zone(0, ms) ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();

        let naive = NaiveDate::from_ymd_opt(2025, 1, 21)
            .unwrap()
            .and_hms_opt(1, 40, 2)
            .unwrap();

        let east8 = DataRecord::from(vec![FieldStorage::from_owned(DataField::from_time(
            "log_time",
            DateTimeValue::with_offset(naive, FixedOffset::east_opt(8 * 3600).unwrap()),
        ))]);
        let utc = DataRecord::from(vec![FieldStorage::from_owned(DataField::from_time(
            "log_time",
            DateTimeValue::with_offset(naive, FixedOffset::east_opt(0).unwrap()),
        ))]);

        let east8_out = model.transform_async(east8, cache).await;
        let utc_out = model.transform_async(utc, cache).await;

        let ts_of = |record: &DataRecord| -> i64 {
            match record.field("occur_time").expect("occur_time").get_value() {
                Value::Int(ts) => *ts,
                other => panic!("occur_time should be int, got {other:?}"),
            }
        };

        assert_eq!(ts_of(&east8_out), 1_737_394_802_000);
        assert_eq!(ts_of(&utc_out), 1_737_423_602_000);
        assert_eq!(ts_of(&utc_out) - ts_of(&east8_out), 8 * 3600 * 1000);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_offset_wins_over_any_zone_and_unit() {
        use chrono::{FixedOffset, NaiveDate};
        use wp_model_core::model::{DateTimeValue, Value};

        let cache = &mut FieldQueryCache::default();
        let mut conf = r#"
        name : test
        ---
        secs_zone8 = pipe read(log_time) | Time::to_ts_zone(8, s) ;
        secs_default = pipe read(log_time) | Time::to_ts ;
        ms_zone_minus5 = pipe read(log_time) | Time::to_ts_ms(-5) ;
         "#;
        let model = oml_parse_raw(&mut conf).await.assert();

        let naive = NaiveDate::from_ymd_opt(2026, 11, 27)
            .unwrap()
            .and_hms_opt(14, 4, 0)
            .unwrap();
        let src = DataRecord::from(vec![FieldStorage::from_owned(DataField::from_time(
            "log_time",
            DateTimeValue::with_offset(naive, FixedOffset::east_opt(8 * 3600).unwrap()),
        ))]);
        let out = model.transform_async(src, cache).await;

        let int_of = |name: &str| match out.field(name).expect(name).get_value() {
            Value::Int(v) => *v,
            other => panic!("{name} should be int, got {other:?}"),
        };
        // 14:04+08:00 == 06:04Z，三种写法必须落在同一瞬间
        assert_eq!(int_of("secs_zone8"), 1_795_759_440);
        assert_eq!(int_of("secs_default"), 1_795_759_440);
        assert_eq!(int_of("ms_zone_minus5"), 1_795_759_440_000);
    }
}
