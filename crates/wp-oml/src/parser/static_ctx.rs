use std::cell::RefCell;
use std::collections::HashSet;

use winnow::ascii::multispace0;
use winnow::error::{ContextError, ErrMode};
use winnow::stream::Stream;
use wp_primitives::Parser;
use wp_primitives::WResult;
use wp_primitives::atom::take_var_name;

use crate::language::PreciseEvaluator;

thread_local! {
    static STATIC_SYMBOLS: RefCell<Option<HashSet<String>>> = const { RefCell::new(None) };
    /// 当前正在解析的模型名（供 `privacy_stats` 在解析期登记计数槽）。
    static PARSING_MODEL: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// 进入一个 OML 模型文件的解析作用域；`Drop` 时清除。
///
/// 解析是同步的（winnow），因此不存在跨 await 的状态泄漏；
/// 未在模型上下文内构造的算子会落 `<unknown>`，便于暴露接线遗漏。
pub struct ModelScope;

impl ModelScope {
    pub fn enter(name: &str) -> Self {
        PARSING_MODEL.with(|ctx| *ctx.borrow_mut() = Some(name.to_string()));
        Self
    }
}

impl Drop for ModelScope {
    fn drop(&mut self) {
        PARSING_MODEL.with(|ctx| *ctx.borrow_mut() = None);
    }
}

/// 当前正在解析的模型名。
pub fn current_model() -> Option<String> {
    PARSING_MODEL.with(|ctx| ctx.borrow().clone())
}

pub fn install_symbols(symbols: Vec<String>) {
    STATIC_SYMBOLS.with(|ctx| {
        if symbols.is_empty() {
            *ctx.borrow_mut() = None;
        } else {
            *ctx.borrow_mut() = Some(symbols.into_iter().collect());
        }
    });
}

pub fn clear_symbols() {
    STATIC_SYMBOLS.with(|ctx| {
        *ctx.borrow_mut() = None;
    });
}

fn contains(name: &str) -> bool {
    STATIC_SYMBOLS.with(|ctx| {
        ctx.borrow()
            .as_ref()
            .map(|set| set.contains(name))
            .unwrap_or(false)
    })
}

pub fn parse_static_value(data: &mut &str) -> WResult<PreciseEvaluator> {
    let cp = data.checkpoint();
    multispace0.parse_next(data)?;
    match take_var_name.parse_next(data) {
        Ok(name) => {
            if contains(name) {
                Ok(PreciseEvaluator::StaticSymbol(name.to_string()))
            } else {
                data.reset(&cp);
                Err(ErrMode::Backtrack(ContextError::new()))
            }
        }
        Err(_) => {
            data.reset(&cp);
            Err(ErrMode::Backtrack(ContextError::new()))
        }
    }
}
