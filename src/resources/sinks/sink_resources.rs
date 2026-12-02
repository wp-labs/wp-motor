use std::sync::Arc;

use derive_getters::Getters;
use oml::language::{DataModel, OmlSet};

/// 已解析到某个 sink group 的 set + 选中的 item 下标。
///
/// `items` 是 `set.items()` 的下标，顺序在分配阶段被排序，保证运行期输出稳定。
#[derive(Clone, Debug)]
pub struct ResolvedSet {
    set: Arc<OmlSet>,
    items: Vec<usize>,
}

impl ResolvedSet {
    pub(crate) fn new(set: Arc<OmlSet>, items: Vec<usize>) -> Self {
        Self { set, items }
    }

    pub fn set(&self) -> &OmlSet {
        &self.set
    }

    pub fn items(&self) -> &[usize] {
        &self.items
    }
}

#[derive(Getters, Clone, Default)]
pub struct SinkResUnit {
    sets: Vec<ResolvedSet>,
}

impl SinkResUnit {
    /// 兼容旧 API：把单个模型包装成退化 set（单 item）。
    pub fn push_model(&mut self, mdl: DataModel) {
        if let DataModel::Object(obj) = mdl {
            let set = OmlSet::from_single_model(obj);
            self.sets.push(ResolvedSet::new(Arc::new(set), vec![0]));
        }
    }

    pub(crate) fn push_set(&mut self, set: ResolvedSet) {
        self.sets.push(set);
    }

    pub fn use_null() -> Self {
        Self { sets: Vec::new() }
    }
}
