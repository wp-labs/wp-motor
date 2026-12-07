//! issue #382：整对象透传 + 注入。
//!
//! WPL 侧用 `obj@metric` 把帧里的 `metric` 整体收成一个 `Obj` 字段，OML 侧用
//! `object { * = read(metric); ... }` 展开该对象，再注入 `tenant_id` 等选择类
//! label。这样指标契约（动态 label）新增维度时不再需要手写枚举。
use oml::core::AsyncDataTransformer;
use oml::parser::oml_parse_raw;
use wp_knowledge::cache::FieldQueryCache;
use wp_model_core::model::types::value::ObjectValue;
use wp_model_core::model::{DataField, DataRecord, FieldStorage, Value};

const MODEL: &str = r#"
name : metric_passthrough
---
metric : obj = object {
    * = read(metric);
    tenant_id = read(option:[tenant_id]);
};
"#;

fn metric_obj(tenant_already_present: bool) -> ObjectValue {
    let mut metric = ObjectValue::new();
    for (k, v) in [
        ("__name__", "pg.io.bytes.total"),
        ("agent", "agent-host-x"),
        ("kind", "pg_metrics"),
        ("op", "read"),
        ("backend", "wal"),
    ] {
        metric.insert(
            k.to_string(),
            FieldStorage::from_owned(DataField::from_chars(k, v)),
        );
    }
    if tenant_already_present {
        metric.insert(
            "tenant_id".to_string(),
            FieldStorage::from_owned(DataField::from_chars("tenant_id", "from-frame")),
        );
    }
    metric
}

fn source(metric: Option<ObjectValue>, tenant_id: Option<&str>) -> DataRecord {
    let mut items = Vec::new();
    if let Some(metric) = metric {
        items.push(FieldStorage::from_owned(DataField::from_obj(
            "metric", metric,
        )));
    }
    if let Some(tenant_id) = tenant_id {
        items.push(FieldStorage::from_owned(DataField::from_chars(
            "tenant_id",
            tenant_id,
        )));
    }
    DataRecord::from(items)
}

async fn eval(src: DataRecord) -> DataRecord {
    let mut code: &str = MODEL;
    let model = oml_parse_raw(&mut code).await.expect("parse oml");
    let cache = &mut FieldQueryCache::default();
    model.transform_async(src, cache).await
}

fn output_metric(out: &DataRecord) -> &ObjectValue {
    let field = out.field("metric").expect("metric").as_field();
    assert_eq!(field.get_meta(), &wp_model_core::model::DataType::Obj);
    let Value::Obj(obj) = field.get_value() else {
        panic!("metric should be Obj, got {:?}", field.get_value());
    };
    obj
}

#[tokio::test]
async fn spreads_all_source_keys_and_injects_tenant_id() {
    let out = eval(source(Some(metric_obj(false)), Some("t-1"))).await;
    let metric = output_metric(&out);

    // 契约外的动态 label 原样保留。
    for (k, v) in [
        ("__name__", "pg.io.bytes.total"),
        ("op", "read"),
        ("backend", "wal"),
    ] {
        assert!(
            matches!(metric.get(k).unwrap().get_value(), Value::Chars(x) if x == v),
            "missing spread key {k}"
        );
    }
    // 选择类 label 仍可注入。
    assert!(matches!(
        metric.get("tenant_id").unwrap().get_value(),
        Value::Chars(v) if v == "t-1"
    ));
}

#[tokio::test]
async fn explicit_member_overrides_spread_key() {
    let out = eval(source(Some(metric_obj(true)), Some("t-1"))).await;
    let metric = output_metric(&out);
    assert!(matches!(
        metric.get("tenant_id").unwrap().get_value(),
        Value::Chars(v) if v == "t-1"
    ));
}

#[tokio::test]
async fn read_copies_whole_obj_field() {
    let mut code: &str = r#"
name : metric_copy
---
metric = read(metric);
"#;
    let model = oml_parse_raw(&mut code).await.expect("parse oml");
    let cache = &mut FieldQueryCache::default();
    let out = model
        .transform_async(source(Some(metric_obj(false)), None), cache)
        .await;
    let metric = output_metric(&out);
    assert!(metric.get("op").is_some());
    assert!(metric.get("backend").is_some());
}

#[tokio::test]
async fn missing_tenant_id_does_not_inject_empty_value() {
    let out = eval(source(Some(metric_obj(false)), None)).await;
    let metric = output_metric(&out);
    assert!(metric.get("tenant_id").is_none());
    assert!(metric.get("op").is_some());
}

#[tokio::test]
async fn later_spread_overrides_earlier_named_member() {
    let model = r#"
name : order
---
metric = object {
    tenant_id = read(option:[tenant_id]);
    * = read(metric);
};
"#;
    let mut code: &str = model;
    let model = oml_parse_raw(&mut code).await.expect("parse oml");
    let cache = &mut FieldQueryCache::default();
    let out = model
        .transform_async(source(Some(metric_obj(true)), Some("flat-value")), cache)
        .await;
    let metric = output_metric(&out);
    assert!(matches!(
        metric.get("tenant_id").unwrap().get_value(),
        Value::Chars(v) if v == "from-frame"
    ));
}

#[tokio::test]
async fn spread_works_in_nested_object() {
    let model = r#"
name : nested_spread
---
payload : obj = object {
    inner = object {
        * = read(metric);
        tenant_id = read(option:[tenant_id]);
    };
};
"#;
    let mut code: &str = model;
    let model = oml_parse_raw(&mut code).await.expect("parse oml");
    let cache = &mut FieldQueryCache::default();
    let out = model
        .transform_async(source(Some(metric_obj(false)), Some("t-1")), cache)
        .await;
    let payload = out.field("payload").expect("payload").as_field();
    let Value::Obj(payload) = payload.get_value() else {
        panic!("payload should be Obj");
    };
    let Value::Obj(inner) = payload.get("inner").unwrap().get_value() else {
        panic!("inner should be Obj");
    };
    assert!(inner.get("op").is_some());
    assert!(matches!(
        inner.get("tenant_id").unwrap().get_value(),
        Value::Chars(v) if v == "t-1"
    ));
}

#[tokio::test]
async fn spread_works_inside_array_item() {
    let model = r#"
name : array_spread
---
items = array {
    object { * = read(metric); };
};
"#;
    let mut code: &str = model;
    let model = oml_parse_raw(&mut code).await.expect("parse oml");
    let cache = &mut FieldQueryCache::default();
    let out = model
        .transform_async(source(Some(metric_obj(false)), None), cache)
        .await;
    let items = out.field("items").expect("items").as_field();
    let Value::Array(items) = items.get_value() else {
        panic!("items should be Array");
    };
    assert_eq!(items.len(), 1);
    let Value::Obj(first) = items[0].get_value() else {
        panic!("items[0] should be Obj");
    };
    assert!(matches!(
        first.get("op").unwrap().get_value(),
        Value::Chars(v) if v == "read"
    ));
}

#[tokio::test]
async fn non_object_source_is_not_spread() {
    let model = r#"
name : non_obj_spread
---
box = object {
    * = read(raw);
    tenant_id = read(option:[tenant_id]);
};
"#;
    let mut code: &str = model;
    let model = oml_parse_raw(&mut code).await.expect("parse oml");
    let cache = &mut FieldQueryCache::default();
    let src = DataRecord::from(vec![
        FieldStorage::from_owned(DataField::from_chars("raw", "not-an-obj")),
        FieldStorage::from_owned(DataField::from_chars("tenant_id", "t-1")),
    ]);
    let out = model.transform_async(src, cache).await;
    let boxed = out.field("box").expect("box").as_field();
    let Value::Obj(boxed) = boxed.get_value() else {
        panic!("box should be Obj");
    };
    assert!(boxed.get("raw").is_none());
    assert!(boxed.get("tenant_id").is_some());
}

#[tokio::test]
async fn take_source_can_be_spread() {
    let model = r#"
name : take_spread
---
metric : obj = object { * = take(metric); };
"#;
    let mut code: &str = model;
    let model = oml_parse_raw(&mut code).await.expect("parse oml");
    let cache = &mut FieldQueryCache::default();
    let out = model
        .transform_async(source(Some(metric_obj(false)), None), cache)
        .await;
    let metric = output_metric(&out);
    assert!(metric.get("op").is_some());
}

#[tokio::test]
async fn missing_source_still_yields_empty_object() {
    // 源对象缺失时，object 聚合仍会产出一个空 Obj（而不是丢字段），但不会写入空值。
    let out = eval(source(None, None)).await;
    let metric = output_metric(&out);
    assert!(metric.is_empty());
}
