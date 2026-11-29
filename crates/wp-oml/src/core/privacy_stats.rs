//! OML 隐私算子运行期计数（privacy stats）。
//!
//! 目标：回答「脱敏到底真实处理了多少数据」，而不只是「配了没有」。
//!
//! 设计要点：
//! - 计数点在各算子的 `value_cacu` 里 —— 只有那里知道「真脱了 / 没命中 / 输入为空 / fail-closed」；
//! - 维度（模型 × 算子 × kind）在**解析期**由 [`declare`] 一次性确定，运行期不做任何查表；
//! - 热路径只有一次 `fetch_add(Relaxed)`：每个线程写自己独占的分片，不存在跨核共享写
//!   （实测 8 线程共享计数器 23.2ns/次 → 独占分片 0.25ns/次）；
//! - [`snapshot`] 用 `swap(0)` 取增量，交给 `wp-motor` 的 `MetricCollectors` 聚合成指标。
//!
//! 与 `diagnostics` 的区别：不 feature 门控、不加锁、不在 TLS 里存业务数据
//! （TLS 只缓存一个分片下标，任务跨线程迁移最多影响「记到哪一片」，[`snapshot`] 会全部求和）。

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// 槽注册表上限。每槽占 `分片数 × 128 B`（分片数按核数取 8~64），
/// 1024 槽即内存上限约 8 MB；超出的算子共用 `<overflow>` 槽，计数不丢。
pub const MAX_SLOTS: usize = 1024;
/// 解析上下文缺失时的模型名（单测、片段解析），便于暴露接线遗漏。
pub const UNKNOWN_MODEL: &str = "<unknown>";
/// 超过 [`MAX_SLOTS`] 后所有算子共享的模型名。
pub const OVERFLOW_MODEL: &str = "<overflow>";

/// 参与计数的隐私算子。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Op {
    Mask,
    MaskText,
    Hash,
    Tokenize,
}

impl Op {
    pub fn name(self) -> &'static str {
        match self {
            Self::Mask => "mask",
            Self::MaskText => "mask_text",
            Self::Hash => "hash",
            Self::Tokenize => "tokenize",
        }
    }

    /// `no_match` 与 `fragments` 只对「在文本里扫描片段」的算子有意义。
    pub fn supports_scan(self) -> bool {
        matches!(self, Self::MaskText)
    }
}

/// fail-closed 的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// 值不是可处理的标量（复合值等）。
    TypeMismatch,
    /// 密钥/盐缺失或不可用。
    SecretMissing,
}

impl ErrorKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::TypeMismatch => "type_mismatch",
            Self::SecretMissing => "secret_missing",
        }
    }
}

/// 一次算子调用的分类结果（四态互斥且穷尽）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// 输出与输入不同，确有安全处理发生。
    Applied,
    /// 扫描契约下没有任何片段命中。
    NoMatch,
    /// 输入为空串或缺失，算子原样返回。
    Empty,
    /// fail-closed：输出被替换为占位符。
    Error(ErrorKind),
}

/// 一条待导出的计数行。`count` 为 0 的行同样要导出（保证指标有稳定的 0 线）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub outcome: &'static str,
    pub reason: &'static str,
    pub count: u64,
}

const REASON_NONE: &str = "none";

/// 一个线程的独占计数器块。128 B 对齐，保证不同线程永不共享缓存行。
#[repr(align(128))]
#[derive(Debug, Default)]
struct Shard {
    applied: AtomicU64,
    no_match: AtomicU64,
    empty: AtomicU64,
    error_type_mismatch: AtomicU64,
    error_secret_missing: AtomicU64,
    fragments: AtomicU64,
}

impl Shard {
    fn take(&self) -> ShardValues {
        ShardValues {
            applied: self.applied.swap(0, Ordering::Relaxed),
            no_match: self.no_match.swap(0, Ordering::Relaxed),
            empty: self.empty.swap(0, Ordering::Relaxed),
            error_type_mismatch: self.error_type_mismatch.swap(0, Ordering::Relaxed),
            error_secret_missing: self.error_secret_missing.swap(0, Ordering::Relaxed),
            fragments: self.fragments.swap(0, Ordering::Relaxed),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct ShardValues {
    applied: u64,
    no_match: u64,
    empty: u64,
    error_type_mismatch: u64,
    error_secret_missing: u64,
    fragments: u64,
}

/// 一个「模型 × 算子 × kind」共享的计数槽；解析期分配，运行期只读。
#[derive(Debug)]
pub struct Slot {
    model: Arc<str>,
    op: Op,
    kind: &'static str,
    shards: Box<[Shard]>,
}

impl Slot {
    fn new(model: Arc<str>, op: Op, kind: &'static str) -> Self {
        let count = shard_count();
        let shards = (0..count).map(|_| Shard::default()).collect::<Vec<_>>();
        Self {
            model,
            op,
            kind,
            shards: shards.into_boxed_slice(),
        }
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn op(&self) -> Op {
        self.op
    }

    pub fn kind(&self) -> &'static str {
        self.kind
    }

    /// 记录一次成功处理；`fragments` 仅扫描型算子使用（整值算子传 0）。
    pub fn rec_applied(&self, fragments: u64) {
        let shard = self.shard();
        shard.applied.fetch_add(1, Ordering::Relaxed);
        if fragments > 0 {
            shard.fragments.fetch_add(fragments, Ordering::Relaxed);
        }
    }

    /// 记录一次扫描无命中。
    pub fn rec_no_match(&self) {
        self.shard().no_match.fetch_add(1, Ordering::Relaxed);
    }

    /// 记录一次空值/缺失（原样返回，未做任何处理）。
    pub fn rec_empty(&self) {
        self.shard().empty.fetch_add(1, Ordering::Relaxed);
    }

    /// 记录一次 fail-closed；`fragments` 为已替换的片段数（通常为 0）。
    pub fn rec_error(&self, kind: ErrorKind, fragments: u64) {
        let shard = self.shard();
        match kind {
            ErrorKind::TypeMismatch => &shard.error_type_mismatch,
            ErrorKind::SecretMissing => &shard.error_secret_missing,
        }
        .fetch_add(1, Ordering::Relaxed);
        if fragments > 0 {
            shard.fragments.fetch_add(fragments, Ordering::Relaxed);
        }
    }

    /// 按 [`Outcome`] 计数；`None` 槽（算子未登记）直接跳过。
    pub fn record(&self, outcome: Outcome, fragments: u64) {
        match outcome {
            Outcome::Applied => self.rec_applied(fragments),
            Outcome::NoMatch => self.rec_no_match(),
            Outcome::Empty => self.rec_empty(),
            Outcome::Error(kind) => self.rec_error(kind, fragments),
        }
    }

    #[inline]
    fn shard(&self) -> &Shard {
        // 线程数超过分片数时回绕复用：只影响缓存行，不影响正确性。
        &self.shards[shard_id() % self.shards.len()]
    }

    fn take(&self) -> SlotSnapshot {
        let mut total = ShardValues::default();
        for shard in self.shards.iter() {
            let v = shard.take();
            total.applied += v.applied;
            total.no_match += v.no_match;
            total.empty += v.empty;
            total.error_type_mismatch += v.error_type_mismatch;
            total.error_secret_missing += v.error_secret_missing;
            total.fragments += v.fragments;
        }
        SlotSnapshot {
            model: self.model.clone(),
            op: self.op,
            kind: self.kind,
            applied: total.applied,
            no_match: total.no_match,
            empty: total.empty,
            error_type_mismatch: total.error_type_mismatch,
            error_secret_missing: total.error_secret_missing,
            fragments: total.fragments,
        }
    }
}

/// 一个槽在「上次快照以来」的增量。
#[derive(Clone, Debug)]
pub struct SlotSnapshot {
    pub model: Arc<str>,
    pub op: Op,
    pub kind: &'static str,
    pub applied: u64,
    pub no_match: u64,
    pub empty: u64,
    pub error_type_mismatch: u64,
    pub error_secret_missing: u64,
    pub fragments: u64,
}

impl SlotSnapshot {
    /// 安全处理的数据条数（四态之和）。
    pub fn handled(&self) -> u64 {
        self.applied
            + self.no_match
            + self.empty
            + self.error_type_mismatch
            + self.error_secret_missing
    }

    /// 待导出的计数行。0 值行也返回：指标需要稳定的 0 线，
    /// 否则「配了但一直没跑」在时间序列上根本不可见。
    pub fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::with_capacity(5);
        rows.push(Row {
            outcome: "applied",
            reason: REASON_NONE,
            count: self.applied,
        });
        if self.op.supports_scan() {
            rows.push(Row {
                outcome: "no_match",
                reason: REASON_NONE,
                count: self.no_match,
            });
        }
        rows.push(Row {
            outcome: "empty",
            reason: REASON_NONE,
            count: self.empty,
        });
        rows.push(Row {
            outcome: "error",
            reason: ErrorKind::TypeMismatch.name(),
            count: self.error_type_mismatch,
        });
        rows.push(Row {
            outcome: "error",
            reason: ErrorKind::SecretMissing.name(),
            count: self.error_secret_missing,
        });
        rows
    }
}

struct Registry {
    slots: Vec<&'static Slot>,
    index: HashMap<(Arc<str>, Op, &'static str), usize>,
}

impl Registry {
    fn new() -> Self {
        Self {
            slots: Vec::new(),
            index: HashMap::new(),
        }
    }

    fn lookup(&self, key: &(Arc<str>, Op, &'static str)) -> Option<&'static Slot> {
        self.index.get(key).map(|idx| self.slots[*idx])
    }

    fn insert(&mut self, slot: &'static Slot) {
        let idx = self.slots.len();
        self.index
            .insert((slot.model.clone(), slot.op, slot.kind), idx);
        self.slots.push(slot);
    }
}

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(Registry::new()))
}

static OVERFLOW_WARNED: AtomicBool = AtomicBool::new(false);

/// 分片数：按核数取 `clamp(2 × cores, 8, 64)` 向上取 2 的幂，进程内只算一次。
fn shard_count() -> usize {
    static COUNT: OnceLock<usize> = OnceLock::new();
    *COUNT.get_or_init(|| {
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        (cores * 2).clamp(8, 64).next_power_of_two().min(64)
    })
}

thread_local! {
    /// 当前线程的分片下标；首次使用时从 [`NEXT_SHARD_ID`] 领取。
    static SHARD_ID: Cell<usize> = const { Cell::new(usize::MAX) };
}

static NEXT_SHARD_ID: AtomicU64 = AtomicU64::new(0);

#[inline]
fn shard_id() -> usize {
    SHARD_ID.with(|cell| {
        let mut id = cell.get();
        if id == usize::MAX {
            id = NEXT_SHARD_ID.fetch_add(1, Ordering::Relaxed) as usize;
            cell.set(id);
        }
        id
    })
}

/// 解析期登记一个「模型 × 算子 × kind」。同一组合返回同一个槽。
///
/// 超出 [`MAX_SLOTS`] 后落 `<overflow>` 槽（按 kind 区分），并只告警一次。
pub fn declare(model: &str, op: Op, kind: &'static str) -> &'static Slot {
    let mut reg = registry()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    // 先按真实键查：已登记过的算子（例如模型热加载重新解析）必须命中原来的槽，
    // 否则挂满容量后会把老模型的计数错记到 `<overflow>`。
    let real_key = (Arc::from(model), op, kind);
    if let Some(slot) = reg.lookup(&real_key) {
        return slot;
    }
    let model = overflow_checked_model(reg.slots.len(), max_slots(), model, &OVERFLOW_WARNED);
    let key = (model.clone(), op, kind);
    if let Some(slot) = reg.lookup(&key) {
        return slot;
    }
    let slot: &'static Slot = Box::leak(Box::new(Slot::new(model, op, kind)));
    reg.insert(slot);
    slot
}

/// 注册表容量上限；测试可覆盖。
fn max_slots() -> usize {
    #[cfg(test)]
    {
        let overridden = MAX_SLOTS_OVERRIDE.load(Ordering::Relaxed);
        if overridden > 0 {
            return overridden as usize;
        }
    }
    MAX_SLOTS
}

#[cfg(test)]
static MAX_SLOTS_OVERRIDE: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
fn set_max_slots_for_tests(limit: Option<usize>) {
    MAX_SLOTS_OVERRIDE.store(limit.unwrap_or(0) as u64, Ordering::Relaxed);
}

/// 决定这次登记用真实模型名还是 `<overflow>`。
fn overflow_checked_model(
    declared: usize,
    limit: usize,
    model: &str,
    warned: &AtomicBool,
) -> Arc<str> {
    if declared >= limit {
        if !warned.swap(true, Ordering::Relaxed) {
            log::warn!(
                "privacy stats: more than {limit} privacy operators declared; \
                 the rest share the '{OVERFLOW_MODEL}' bucket"
            );
        }
        Arc::from(OVERFLOW_MODEL)
    } else {
        Arc::from(model)
    }
}

/// 取出上次快照以来的增量（`swap(0)` 语义）。
///
/// 返回**已登记的全部槽**，包括全 0 的槽 —— 上层据此导出 0 值行。
pub fn snapshot() -> Vec<SlotSnapshot> {
    let reg = registry()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reg.slots.iter().map(|slot| slot.take()).collect()
}

/// 已登记的槽数量（启动摘要、诊断用）。
pub fn declared_count() -> usize {
    registry()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .slots
        .len()
}

/// 启动摘要：每个已声明模型 → 去重后的 `(op, kind)` 组合（按模型名排序）。
pub fn summary() -> Vec<(String, Vec<(&'static str, &'static str)>)> {
    let reg = registry()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let mut grouped: BTreeMap<String, BTreeSet<(&'static str, &'static str)>> = BTreeMap::new();
    for slot in reg.slots.iter() {
        grouped
            .entry(slot.model().to_string())
            .or_default()
            .insert((slot.op().name(), slot.kind()));
    }
    grouped
        .into_iter()
        .map(|(model, ops)| (model, ops.into_iter().collect()))
        .collect()
}

#[cfg(test)]
pub(crate) fn reset_for_tests() {
    let mut reg = registry()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reg.slots.clear();
    reg.index.clear();
    OVERFLOW_WARNED.store(false, Ordering::Relaxed);
}

/// 测试用：取走指定槽的增量（不存在时返回 `None`）。
#[cfg(test)]
pub(crate) fn take_by(model: &str, op: Op, kind: &str) -> Option<SlotSnapshot> {
    let reg = registry()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reg.slots
        .iter()
        .find(|slot| slot.model() == model && slot.op() == op && slot.kind() == kind)
        .map(|slot| slot.take())
}

/// 所有计数相关用例（包括其它模块的算子级用例）共用这一把锁。
/// 用 tokio 的 Mutex：算子级用例要在 `await` 期间持有它（`current_thread` 运行时下串行化进程级状态）。
#[cfg(test)]
pub(crate) static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(test)]
mod tests {
    use super::*;

    fn lock() -> tokio::sync::MutexGuard<'static, ()> {
        let guard = TEST_LOCK.blocking_lock();
        reset_for_tests();
        guard
    }

    #[test]
    fn declare_dedupes_same_model_op_kind() {
        let _g = lock();
        let a = declare("m1", Op::Mask, "mobile");
        let b = declare("m1", Op::Mask, "mobile");
        assert!(std::ptr::eq(a, b));
        assert_eq!(declared_count(), 1);
    }

    #[test]
    fn declare_separates_kind_and_op() {
        let _g = lock();
        declare("m2", Op::Mask, "mobile");
        declare("m2", Op::Mask, "ip");
        declare("m2", Op::MaskText, "mobile");
        assert_eq!(declared_count(), 3);
    }

    #[test]
    fn applied_counts_fragments_for_scan_ops() {
        let _g = lock();
        let slot = declare("m3", Op::MaskText, "pii");
        slot.rec_applied(3);
        slot.rec_applied(2);
        slot.rec_no_match();
        let snaps = snapshot();
        let s = snaps.iter().find(|s| &*s.model == "m3").expect("slot");
        assert_eq!(s.applied, 2);
        assert_eq!(s.fragments, 5);
        assert_eq!(s.no_match, 1);
        assert_eq!(s.handled(), 3);
    }

    #[test]
    fn whole_value_ops_never_count_fragments() {
        let _g = lock();
        let slot = declare("m4", Op::Mask, "mobile");
        slot.rec_applied(0);
        slot.rec_empty();
        let s = snapshot().into_iter().find(|s| &*s.model == "m4").unwrap();
        assert_eq!(s.fragments, 0);
        assert_eq!(s.applied, 1);
        assert_eq!(s.empty, 1);
        assert_eq!(s.handled(), 2);
    }

    #[test]
    fn errors_are_split_by_reason() {
        let _g = lock();
        let slot = declare("m5", Op::Mask, "ip");
        slot.rec_error(ErrorKind::TypeMismatch, 0);
        slot.rec_error(ErrorKind::SecretMissing, 0);
        slot.rec_error(ErrorKind::SecretMissing, 0);
        let s = snapshot().into_iter().find(|s| &*s.model == "m5").unwrap();
        assert_eq!(s.error_type_mismatch, 1);
        assert_eq!(s.error_secret_missing, 2);
        assert_eq!(s.handled(), 3);
    }

    #[test]
    fn snapshot_swaps_to_zero() {
        let _g = lock();
        let slot = declare("m6", Op::Mask, "mail");
        slot.rec_applied(0);
        let first = snapshot();
        assert_eq!(first[0].applied, 1);
        let second = snapshot();
        assert_eq!(second.len(), first.len(), "declared slots stay visible");
        assert_eq!(second[0].applied, 0, "swap(0) semantics");
    }

    #[test]
    fn rows_are_stable_and_cover_applicable_outcomes() {
        let _g = lock();
        let whole = declare("m7", Op::Mask, "mobile");
        let scan = declare("m8", Op::MaskText, "pii");
        let snaps = snapshot();
        let whole = snaps.iter().find(|s| &*s.model == "m7").unwrap_or_else(|| {
            let _ = whole;
            panic!("slot")
        });
        let scan = snaps.iter().find(|s| &*s.model == "m8").unwrap_or_else(|| {
            let _ = scan;
            panic!("slot")
        });
        let whole_rows = whole.rows();
        assert_eq!(whole_rows.len(), 4, "mask has no no_match row");
        assert!(whole_rows.iter().all(|r| r.count == 0), "0 rows are kept");
        let scan_rows = scan.rows();
        assert_eq!(scan_rows.len(), 5);
        assert!(scan_rows.iter().any(|r| r.outcome == "no_match"));
        assert!(
            scan_rows
                .iter()
                .filter(|r| r.outcome == "error")
                .all(|r| r.reason != REASON_NONE)
        );
        assert!(
            scan_rows
                .iter()
                .filter(|r| r.outcome != "error")
                .all(|r| r.reason == REASON_NONE)
        );
    }

    #[test]
    fn multi_thread_counts_are_summed() {
        let _g = lock();
        let slot = declare("m9", Op::Mask, "mobile");
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(move || {
                    for _ in 0..1000 {
                        slot.rec_applied(0);
                    }
                });
            }
        });
        let s = snapshot().into_iter().find(|s| &*s.model == "m9").unwrap();
        assert_eq!(s.applied, 8000);
    }

    #[test]
    fn shard_id_is_stable_within_a_thread() {
        let first = shard_id();
        assert_eq!(first, shard_id());
    }

    #[test]
    fn overflow_bucket_kicks_in_at_the_limit() {
        let warned = AtomicBool::new(false);
        assert_eq!(
            &*overflow_checked_model(0, MAX_SLOTS, "m10", &warned),
            "m10"
        );
        assert_eq!(
            &*overflow_checked_model(MAX_SLOTS, MAX_SLOTS, "m10", &warned),
            OVERFLOW_MODEL
        );
        assert!(warned.load(Ordering::Relaxed), "warns once");
    }

    #[test]
    fn declare_keeps_existing_slot_when_registry_is_full() {
        let _g = lock();
        set_max_slots_for_tests(Some(1));
        let first = declare("cap-a", Op::Mask, "mobile");
        // 第二个模型超容量 → 进 overflow
        let overflow = declare("cap-b", Op::Mask, "mobile");
        assert_eq!(&*overflow.model(), OVERFLOW_MODEL);
        // 已登记过的模型重新解析（热加载）必须拿回原槽，而不是被挤进 overflow。
        let again = declare("cap-a", Op::Mask, "mobile");
        assert!(
            std::ptr::eq(first, again),
            "existing slot must win over the overflow bucket"
        );
        assert_eq!(&*again.model(), "cap-a");
        set_max_slots_for_tests(None);
    }

    #[test]
    fn summary_groups_by_model_and_dedupes() {
        let _g = lock();
        declare("sum_a", Op::Mask, "mobile");
        declare("sum_a", Op::Mask, "mobile");
        declare("sum_a", Op::MaskText, "pii");
        declare("sum_b", Op::Hash, "sha256");
        let summary = summary();
        assert_eq!(summary.len(), 2, "one entry per model: {summary:?}");
        assert_eq!(summary[0].0, "sum_a");
        assert_eq!(
            summary[0].1,
            vec![("mask", "mobile"), ("mask_text", "pii")],
            "deduped and sorted"
        );
        assert_eq!(summary[1], ("sum_b".to_string(), vec![("hash", "sha256")]));
    }

    #[test]
    fn shard_count_is_bounded_power_of_two() {
        let n = shard_count();
        assert!((8..=64).contains(&n));
        assert!(n.is_power_of_two());
    }
}
