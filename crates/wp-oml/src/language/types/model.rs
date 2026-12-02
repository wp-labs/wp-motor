use std::collections::HashMap;
use std::fmt::{Display, Formatter};
use std::sync::Arc;

use crate::language::EvalExp;
use derive_getters::Getters;
use wp_model_core::model::DataField;
use wp_specs::WildArray;

#[derive(Getters, Debug, Clone)]
pub struct ObjModel {
    name: String,
    rules: WildArray,
    enable: bool,
    pub items: Vec<EvalExp>,
    #[getter(skip)]
    pub(crate) static_items: Vec<EvalExp>,
    #[getter(skip)]
    has_temp_fields: bool,
    #[getter(skip)]
    static_fields: HashMap<String, Arc<DataField>>,
}

impl ObjModel {
    pub(crate) fn bind_rules(&mut self, rules_opt: Option<Vec<String>>) {
        if let Some(rules) = rules_opt {
            self.rules = WildArray::new1(rules);
        }
    }

    pub(crate) fn set_enable(&mut self, enable: bool) {
        self.enable = enable;
    }

    pub fn has_temp_fields(&self) -> bool {
        self.has_temp_fields
    }

    pub(crate) fn set_has_temp_fields(&mut self, has_temp: bool) {
        self.has_temp_fields = has_temp;
    }

    pub(crate) fn set_static_fields(&mut self, fields: HashMap<String, Arc<DataField>>) {
        self.static_fields = fields;
    }

    pub fn static_fields(&self) -> &HashMap<String, Arc<DataField>> {
        &self.static_fields
    }
}

impl ObjModel {
    pub fn new(name: String) -> Self {
        Self {
            name,
            rules: WildArray::default(),
            enable: true,
            items: Vec::new(),
            static_items: Vec::new(),
            has_temp_fields: false,
            static_fields: HashMap::new(),
        }
    }
}
impl Display for ObjModel {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "name : {}", self.name)?;
        if !self.rules.is_empty() {
            writeln!(f, "rule: ")?;
            for rule in self.rules.as_ref() {
                writeln!(f, "\t{}", rule)?;
            }
        }
        writeln!(f, "---")?;
        for i in &self.items {
            writeln!(f, "{}", i)?;
        }
        Ok(())
    }
}

/// 一个 OML set 内的单个转换单元：`[[key]]` + 一组 aggregate item。
#[derive(Getters, Debug, Clone)]
pub struct OmlItem {
    pub(crate) key: String,
    pub(crate) model: ObjModel,
}

impl OmlItem {
    pub(crate) fn new(key: String, model: ObjModel) -> Self {
        Self { key, model }
    }
}

/// 一个 OML 订阅单元：`name` + `rule` + N 个 item。
///
/// `rule -> set` 保持 1:1（与原 `rule -> model` 约束一致），`set -> item` 为 1:N。
#[derive(Getters, Debug, Clone)]
pub struct OmlSet {
    pub(crate) name: String,
    pub(crate) rules: WildArray,
    pub(crate) enable: bool,
    pub(crate) items: Vec<OmlItem>,
    #[getter(skip)]
    pub(crate) static_items: Vec<EvalExp>,
    #[getter(skip)]
    pub(crate) static_fields: HashMap<String, Arc<DataField>>,
}

impl OmlSet {
    pub(crate) fn new(name: String, rules: WildArray, enable: bool, items: Vec<OmlItem>) -> Self {
        Self {
            name,
            rules,
            enable,
            items,
            static_items: Vec::new(),
            static_fields: HashMap::new(),
        }
    }

    /// 用单个模型构造一个退化的 set（兼容旧 API / 测试）。
    pub fn from_single_model(model: ObjModel) -> Self {
        let name = model.name().clone();
        let rules = model.rules().clone();
        let enable = *model.enable();
        let item = OmlItem::new(name.clone(), model);
        Self {
            name,
            rules,
            enable,
            items: vec![item],
            static_items: Vec::new(),
            static_fields: HashMap::new(),
        }
    }

    pub fn static_fields(&self) -> &HashMap<String, Arc<DataField>> {
        &self.static_fields
    }

    pub(crate) fn set_static_fields(&mut self, fields: HashMap<String, Arc<DataField>>) {
        self.static_fields = fields;
    }

    /// 按 item key 查找对应的模型。
    pub fn item(&self, key: &str) -> Option<&ObjModel> {
        self.items.iter().find(|i| i.key == key).map(|i| &i.model)
    }

    /// 当前 set 的 rule 是否匹配给定 WPL rule key。
    pub fn is_match(&self, rule_key: &str) -> bool {
        self.rules.as_ref().iter().any(|r| r.matches(rule_key))
    }

    /// 返回匹配给定 rule key 的最长 matcher 长度（用于与现有最长匹配语义对齐）。
    pub fn best_match_len(&self, rule_key: &str) -> Option<usize> {
        self.rules
            .as_ref()
            .iter()
            .filter(|r| r.matches(rule_key))
            .map(|r| r.to_string().len())
            .max()
    }
}

impl Display for OmlSet {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "name : {}", self.name)?;
        if !self.rules.is_empty() {
            writeln!(f, "rule:")?;
            for rule in self.rules.as_ref() {
                writeln!(f, "\t{}", rule)?;
            }
        }
        writeln!(f, "---")?;
        for item in &self.items {
            writeln!(f, "[[{}]]", item.key)?;
            for exp in &item.model.items {
                writeln!(f, "{}", exp)?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Default, Getters, Debug)]
pub struct StubModel {
    rules: WildArray,
}

#[derive(Debug, Clone)]
pub enum DataModel {
    Stub(StubModel),
    Object(ObjModel),
}
impl Default for DataModel {
    fn default() -> Self {
        DataModel::Stub(StubModel::default())
    }
}
impl DataModel {
    pub fn rules(&self) -> &WildArray {
        match self {
            DataModel::Stub(x) => x.rules(),
            DataModel::Object(x) => x.rules(),
        }
    }
    pub fn is_match(&self, rule_key: &str) -> bool {
        for w_rule in self.rules().as_ref() {
            if w_rule.matches(rule_key) {
                return true;
            }
        }
        false
    }
}

impl DataModel {
    pub fn use_null() -> Self {
        Self::Stub(StubModel::default())
    }
}
