//! Shared sink-filter support: parse `$field <op> <literal>` conditions and
//! evaluate them against a `DataRecord`.
//!
//! This crate is the reusable piece behind sink-level filtering:
//!
//! - [`FieldDataOperator`] / [`WarpConditionParser`]: the condition parser
//!   (built on `wp-condition` + `orion_exp`).
//! - [`SinkFilter`]: compile a condition once, then evaluate per record.
//!
//! The literal syntax mirrors the existing WPL datatype literals:
//! `chars(...)`, `symbol(...)`, `digit(...)` / `int(...)`, `float(...)`,
//! `bool(...)`, `ip(...)`, `time(...)`. Filters are expected to reference
//! output fields by name: `$status == chars(resolved)`.
//!
//! # File format
//!
//! A filter file holds **one expression**. Whole-line comments (`#` or `//` as
//! the first non-whitespace characters) and blank lines are ignored, so a
//! `.cond` file can explain itself:
//!
//! ```text
//! # 恢复事件单独走这个 sink
//! $__wfu_status == chars(resolved)
//! ```
//!
//! Trailing comments on the same line are **not** supported — a `#` inside a
//! literal (`chars(#tag)`) is legitimate, so the parser does not guess where a
//! trailing comment would start.
//!
//! # Deliberate subset of WPL datatypes
//!
//! The literal set is intentionally limited to the types the previous
//! `wp-config` parser accepted via `wp-lang`'s `DataTypeParser::from_str`:
//! `chars`, `symbol`, `int`/`digit`, `float`, `ip`, `bool`, `time`. Every other
//! type name (`ip_net(...)`, `domain(...)`, `array/...`, ...) is a parse error,
//! exactly as before.
//!
//! The reason is dependency weight: `wp-lang` is the full WPL parser, and pulling
//! it into `wp-reactor` is precisely what this shared crate exists to avoid. If a
//! new literal type is needed here, add it **and** keep the two products in sync.

use std::fmt;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use chrono::NaiveDateTime;
use orion_exp::evaluator::{default_compare, evaluate_expression_with_getter};
use orion_exp::{CmpOperator, Comparison, Expression, RustSymbol, ValueGetter};
use winnow::combinator::fail;
use wp_condition::cond::{CmpParser, ConditionParser, SymbolFrom};
use wp_model_core::model::{DataField, DataRecord, DataType, Value};
use wp_primitives::Parser;
use wp_primitives::WResult;
use wp_primitives::atom::{take_parentheses_val, take_var_name};
use wp_primitives::symbol::{ctx_desc, symbol_cmp, symbol_dollar};

/// Parser for `$var <op> <literal>` comparisons over `DataField`.
pub struct FieldDataOperator;

impl CmpParser<DataField, RustSymbol> for FieldDataOperator {
    fn cmp_exp(data: &mut &str) -> WResult<Comparison<DataField, RustSymbol>> {
        // 1) `isset($var)`: existence check, represented as `$var == ignore("")`.
        {
            let mut probe = *data;
            probe = probe.trim_start();
            if probe.starts_with("isset") {
                probe = &probe["isset".len()..];
                probe = probe.trim_start();
                if probe.starts_with('(') {
                    probe = &probe[1..];
                    probe = probe.trim_start();
                    if probe.starts_with('$') {
                        probe = &probe[1..];
                        let mut var_probe = probe;
                        let var_name = take_var_name(&mut var_probe)?;
                        probe = var_probe;
                        probe = probe.trim_start();
                        if probe.starts_with(')') {
                            probe = &probe[1..];
                            *data = probe;
                            return Ok(Comparison::new(
                                CmpOperator::Eq,
                                var_name.to_string(),
                                DataField::from_ignore(""),
                            ));
                        }
                    }
                }
            }
        }

        // 2) `$var <op> <const>`
        symbol_dollar.parse_next(data)?;
        let var_name = take_var_name(data)?;
        let op = symbol_cmp.parse_next(data)?;
        let target = datatype_literal(data)?;
        Ok(Comparison::new(
            CmpOperator::op_from(op),
            var_name.to_string(),
            target,
        ))
    }
}

/// WPL condition parser bound to `DataField` / `RustSymbol`.
pub type WarpConditionParser = ConditionParser<DataField, FieldDataOperator, RustSymbol>;

/// `chars(...) | digit(...) | int(...) | float(...) | bool(...) | ip(...) | time(...)`.
fn datatype_literal(data: &mut &str) -> WResult<DataField> {
    let name = take_var_name.parse_next(data)?;
    let value = take_parentheses_val.parse_next(data)?;
    let meta = match name {
        // WPL aliases retained by `wp-lang`; keep the same behavior.
        "digit" => DataType::Int,
        "bad_json" | "xml" => DataType::Chars,
        "kvarr_raw" => DataType::KvArr,
        other => match DataType::from(other) {
            Ok(meta) => meta,
            Err(_) => return cut_fail("sink filter: unknown literal type"),
        },
    };

    match meta {
        DataType::Chars => Ok(DataField::from_chars("", value)),
        DataType::Symbol => Ok(DataField::from_symbol("", value)),
        DataType::Int => match value.parse::<i64>() {
            Ok(v) => Ok(DataField::from_int("", v)),
            Err(_) => cut_fail("sink filter: invalid int/digit literal"),
        },
        DataType::Float => match value.parse::<f64>() {
            Ok(v) => Ok(DataField::from_float("", v)),
            Err(_) => cut_fail("sink filter: invalid float literal"),
        },
        DataType::Bool => match value.parse::<bool>() {
            Ok(v) => Ok(DataField::from_bool("", v)),
            Err(_) => cut_fail("sink filter: invalid bool literal (true/false)"),
        },
        DataType::IP => match value.parse::<IpAddr>() {
            Ok(v) => Ok(DataField::from_ip("", v)),
            Err(_) => cut_fail("sink filter: invalid ip literal"),
        },
        DataType::Time => match parse_time_literal(&value) {
            Some(v) => Ok(DataField::from_time("", v)),
            None => cut_fail("sink filter: invalid time literal"),
        },
        _ => cut_fail("sink filter: unsupported literal type"),
    }
}

fn cut_fail<T>(msg: &'static str) -> WResult<T> {
    fail.context(ctx_desc(msg)).parse_next(&mut "")
}

/// Accept the timestamp shapes that `wp-lang`'s `parse_time` accepted for WPL
/// `time(...)` literals: plain date-time layouts, RFC 3339 and RFC 2822.
fn parse_time_literal(value: &str) -> Option<NaiveDateTime> {
    const LAYOUTS: &[&str] = &[
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y/%m/%d %H:%M:%S%.f",
        // Common Log Format, e.g. `06/Aug/2019:00:22:10`.
        "%d/%b/%Y:%H:%M:%S",
    ];
    for layout in LAYOUTS {
        if let Ok(parsed) = NaiveDateTime::parse_from_str(value, layout) {
            return Some(parsed);
        }
    }
    if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(value) {
        return Some(parsed.naive_utc());
    }
    chrono::DateTime::parse_from_rfc2822(value)
        .map(|parsed| parsed.naive_utc())
        .ok()
}

// ---------------------------------------------------------------------------
// DataRecord evaluation
// ---------------------------------------------------------------------------

fn evaluate_expression(expr: &Expression<DataField, RustSymbol>, data: &DataRecord) -> bool {
    let getter = RecordGetter(data);
    let cmp = |l: &DataField, r: &DataField, op: CmpOperator| compare_datafield(l, r, op);
    evaluate_expression_with_getter(expr, &getter, &cmp)
}

struct RecordGetter<'a>(&'a DataRecord);

impl ValueGetter<DataField> for RecordGetter<'_> {
    fn get_value(&self, var: &str) -> Option<&DataField> {
        self.0.field(var).map(|storage| storage.as_field())
    }
}

/// Compare two `DataField` values with the same semantics as
/// `wp-data-utils::compare::compare_datafield` (kept in sync deliberately so
/// wp-motor and wp-reactor make identical routing decisions).
fn compare_datafield(left: &DataField, right: &DataField, op: CmpOperator) -> bool {
    // Special: RHS Ignore means existence test.
    if matches!(right.get_value(), Value::Ignore(_)) {
        return true;
    }
    // Type mismatch -> false.
    if std::mem::discriminant(left.get_value()) != std::mem::discriminant(right.get_value()) {
        return false;
    }
    match (left.get_value(), right.get_value()) {
        (Value::Chars(v1), Value::Chars(v2)) => default_compare(v1, v2, op),
        (Value::Symbol(v1), Value::Symbol(v2)) => default_compare(v1, v2, op),
        // Compare by wall clock, matching the long-standing DSL semantics.
        (Value::Time(v1), Value::Time(v2)) => default_compare(&v1.naive(), &v2.naive(), op),
        (Value::Bool(v1), Value::Bool(v2)) => default_compare(v1, v2, op),
        (Value::Int(v1), Value::Int(v2)) => default_compare(v1, v2, op),
        // BigUint does not implement WildcardMatcher: compare manually.
        (Value::BigUint(v1), Value::BigUint(v2)) => match op {
            CmpOperator::Eq => v1 == v2,
            CmpOperator::Ne => v1 != v2,
            CmpOperator::Gt => v1 > v2,
            CmpOperator::Ge => v1 >= v2,
            CmpOperator::Lt => v1 < v2,
            CmpOperator::Le => v1 <= v2,
            CmpOperator::We => false,
        },
        (Value::Hex(v1), Value::Hex(v2)) => default_compare(&v1.0, &v2.0, op),
        (Value::Float(v1), Value::Float(v2)) => default_compare(v1, v2, op),
        (Value::IpNet(v1), Value::IpNet(v2)) => match op {
            CmpOperator::Eq => v1 == v2,
            CmpOperator::Ne => v1 != v2,
            _ => false,
        },
        (Value::IpAddr(v1), Value::IpAddr(v2)) => default_compare(v1, v2, op),
        (Value::Domain(v1), Value::Domain(v2)) => default_compare(&v1.0, &v2.0, op),
        (Value::Email(v1), Value::Email(v2)) => default_compare(&v1.0, &v2.0, op),
        (Value::Url(v1), Value::Url(v2)) => default_compare(&v1.0, &v2.0, op),
        (Value::IdCard(v1), Value::IdCard(v2)) => default_compare(&v1.0, &v2.0, op),
        (Value::MobilePhone(v1), Value::MobilePhone(v2)) => default_compare(&v1.0, &v2.0, op),
        (Value::Ignore(_), Value::Ignore(_)) => true,
        (Value::Null, Value::Null) => true,
        _ => false,
    }
}

/// Drop whole-line comments and keep everything else byte-for-byte.
///
/// A line is a comment when its first non-whitespace characters are `#` or `//`.
/// Only whole lines are removed on purpose:
///
/// - a `#` or `//` **inside** an expression (e.g. `chars(#tag)`) must survive,
///   so we cannot strip from the first `#`/`//` found;
/// - trailing comments (`$f == chars(x)  # why`) stay unsupported — the literal
///   grammar makes a trailing `#` ambiguous. They surface as the usual
///   `unexpected trailing input` parse error.
fn strip_line_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    for line in src.lines() {
        let head = line.trim_start();
        if head.starts_with('#') || head.starts_with("//") {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// A compiled sink filter.
///
/// The condition is parsed once (startup / config load) and evaluated per
/// record on the hot path.
#[derive(Debug, Clone)]
pub struct SinkFilter {
    expr: Expression<DataField, RustSymbol>,
}

impl SinkFilter {
    /// Parse a filter expression (file contents or inline text).
    ///
    /// Whole-line comments (`#` or `//` as the first non-whitespace characters)
    /// and blank lines are ignored, so a `.cond` file can be self-documenting.
    ///
    /// Trailing non-whitespace input is still rejected so a typo cannot silently
    /// truncate the condition.
    pub fn parse(src: &str) -> Result<Self, SinkFilterError> {
        let cleaned = strip_line_comments(src);
        let mut input = cleaned.trim();
        if input.is_empty() {
            return Err(SinkFilterError::Parse {
                detail: "filter expression is empty (only blank lines or comments)".to_string(),
            });
        }
        let expr = WarpConditionParser::exp(&mut input).map_err(|err| SinkFilterError::Parse {
            detail: err.to_string(),
        })?;
        let rest = input.trim();
        if !rest.is_empty() {
            return Err(SinkFilterError::Parse {
                detail: format!("unexpected trailing input: {rest:?}"),
            });
        }
        Ok(Self { expr })
    }

    /// Load a filter from a file. Empty/missing/invalid files are errors.
    ///
    /// A file containing only comments is reported as [`SinkFilterError::Empty`],
    /// same as a zero-byte file: both mean "no condition configured".
    pub fn load(path: impl AsRef<Path>) -> Result<Self, SinkFilterError> {
        let path = path.as_ref();
        let src = std::fs::read_to_string(path).map_err(|source| SinkFilterError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if strip_line_comments(&src).trim().is_empty() {
            return Err(SinkFilterError::Empty {
                path: path.to_path_buf(),
            });
        }
        Self::parse(&src).map_err(|err| match err {
            SinkFilterError::Parse { detail } => SinkFilterError::Parse {
                detail: format!("{}: {detail}", path.display()),
            },
            other => other,
        })
    }

    /// Evaluate the filter against a record. Missing fields are "no match".
    pub fn matches(&self, record: &DataRecord) -> bool {
        evaluate_expression(&self.expr, record)
    }

    /// Decide delivery: `matches == expected`.
    ///
    /// `expected = true` delivers when the condition matches (the default);
    /// `expected = false` inverts it (`filter_expect = false`).
    pub fn deliver(&self, record: &DataRecord, expected: bool) -> bool {
        self.matches(record) == expected
    }

    /// The compiled expression, useful for diagnostics.
    pub fn expression(&self) -> &Expression<DataField, RustSymbol> {
        &self.expr
    }
}

impl fmt::Display for SinkFilter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.expr)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SinkFilterError {
    #[error("failed to read sink filter {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("sink filter {path} is empty")]
    Empty { path: PathBuf },
    #[error("invalid sink filter: {detail}")]
    Parse { detail: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(fields: Vec<DataField>) -> DataRecord {
        let mut record = DataRecord::default();
        for field in fields {
            record.append(field);
        }
        record
    }

    #[test]
    fn parses_and_matches_chars() {
        let filter = SinkFilter::parse("$status == chars(resolved)").unwrap();
        assert!(filter.matches(&record(vec![DataField::from_chars("status", "resolved")])));
        assert!(!filter.matches(&record(vec![DataField::from_chars("status", "firing")])));
    }

    #[test]
    fn parses_and_matches_digit_and_int() {
        let digit = SinkFilter::parse("$cpu >= digit(80)").unwrap();
        assert!(digit.matches(&record(vec![DataField::from_int("cpu", 85)])));
        assert!(!digit.matches(&record(vec![DataField::from_int("cpu", 79)])));

        let int = SinkFilter::parse("$cpu < int(10)").unwrap();
        assert!(int.matches(&record(vec![DataField::from_int("cpu", 9)])));
    }

    #[test]
    fn supports_logic_and_isset() {
        let filter = SinkFilter::parse("$status == chars(resolved) && $cpu >= digit(80)").unwrap();
        let matching = record(vec![
            DataField::from_chars("status", "resolved"),
            DataField::from_int("cpu", 85),
        ]);
        assert!(filter.matches(&matching));

        let exists = SinkFilter::parse("isset($status)").unwrap();
        assert!(exists.matches(&matching));
        assert!(!exists.matches(&record(vec![DataField::from_int("cpu", 85)])));
    }

    #[test]
    fn deliver_honors_filter_expect() {
        let filter = SinkFilter::parse("$status == chars(resolved)").unwrap();
        let resolved = record(vec![DataField::from_chars("status", "resolved")]);
        let firing = record(vec![DataField::from_chars("status", "firing")]);
        assert!(filter.deliver(&resolved, true));
        assert!(!filter.deliver(&firing, true));
        assert!(!filter.deliver(&resolved, false));
        assert!(filter.deliver(&firing, false));
    }

    #[test]
    fn rejects_trailing_input_and_unsupported_literals() {
        assert!(SinkFilter::parse("$status == chars(x) garbage").is_err());
        // Never supported by the previous `wp-config` parser either.
        assert!(SinkFilter::parse("$net == ip_net(10.0.0.0/8)").is_err());
        assert!(SinkFilter::parse("$host == domain(example.com)").is_err());
        assert!(SinkFilter::parse("$time == time(not-a-time)").is_err());
        assert!(SinkFilter::parse("$cpu >= digit(eighty)").is_err());
    }

    #[test]
    fn parses_float_bool_and_symbol_literals() {
        let float = SinkFilter::parse("$ratio > float(0.5)").unwrap();
        assert!(float.matches(&record(vec![DataField::from_float("ratio", 0.6)])));
        assert!(!float.matches(&record(vec![DataField::from_float("ratio", 0.4)])));

        let bool_filter = SinkFilter::parse("$up == bool(true)").unwrap();
        assert!(bool_filter.matches(&record(vec![DataField::from_bool("up", true)])));
        assert!(!bool_filter.matches(&record(vec![DataField::from_bool("up", false)])));

        let symbol = SinkFilter::parse("$level =* symbol(crit*)").unwrap();
        assert!(symbol.matches(&record(vec![DataField::from_symbol("level", "critical")])));
        assert!(!symbol.matches(&record(vec![DataField::from_symbol("level", "warning")])));
    }

    #[test]
    fn parses_time_literals_in_several_shapes() {
        let stamp =
            NaiveDateTime::parse_from_str("2026-12-10 09:30:00", "%Y-%m-%d %H:%M:%S").unwrap();
        let rec = record(vec![DataField::from_time("ts", stamp)]);

        for literal in [
            "2026-12-10 09:30:00",
            "2026-12-10T09:30:00",
            "2026/12/10 09:30:00",
            "2026-12-10T09:30:00Z",
            "2026-12-10 09:30:00.000",
        ] {
            let filter = SinkFilter::parse(&format!("$ts == time({literal})")).unwrap();
            assert!(filter.matches(&rec), "literal {literal} should match");
        }

        // A literal pointing at a different instant must not match.
        let other = SinkFilter::parse("$ts == time(2026-12-10 09:30:01)").unwrap();
        assert!(!other.matches(&rec));
    }

    #[test]
    fn parses_with_leading_and_inner_full_line_comments() {
        let src = "\
# 告警事实表：只要 firing\n\n// 与 __wfu_status 的取值对齐\n$__wfu_status == chars(firing)\n";
        let filter = SinkFilter::parse(src).unwrap();
        assert!(filter.matches(&record(vec![DataField::from_chars(
            "__wfu_status",
            "firing"
        )])));
        assert!(!filter.matches(&record(vec![DataField::from_chars(
            "__wfu_status",
            "resolved"
        )])));
    }

    #[test]
    fn indented_expression_line_is_parsed() {
        // 注释剥离保留原始行内容，所以表达式行带缩进也必须能解析。
        let filter = SinkFilter::parse("# c\n    $level == chars(critical)\n").unwrap();
        assert!(filter.matches(&record(vec![DataField::from_chars("level", "critical")])));
    }

    #[test]
    fn hash_inside_a_literal_survives_comment_stripping() {
        // 只剔**整行**注释：字面量里的 `#` / `//` 不能被当成注释剥掉。
        let filter = SinkFilter::parse("$tag == chars(#tag)").unwrap();
        assert!(filter.matches(&record(vec![DataField::from_chars("tag", "#tag")])));

        let url = SinkFilter::parse("$u == chars(http://a/b)").unwrap();
        assert!(url.matches(&record(vec![DataField::from_chars("u", "http://a/b")])));
    }

    #[test]
    fn trailing_comment_is_still_rejected() {
        // 行内尾注释不支持：`#` 可能属于字面量，解析器不猜边界。
        let err = SinkFilter::parse("$status == chars(x)  # why").unwrap_err();
        assert!(matches!(err, SinkFilterError::Parse { .. }));
    }

    #[test]
    fn comments_only_input_is_rejected() {
        let err = SinkFilter::parse("# only a comment\n// and another\n").unwrap_err();
        match err {
            SinkFilterError::Parse { detail } => assert!(detail.contains("empty"), "{detail}"),
            other => panic!("expected Parse error, got {other:?}"),
        }
    }

    #[test]
    fn load_reports_comments_only_file_as_empty() {
        let dir = std::env::temp_dir().join(format!("wp-sink-filter-cc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("comments.cond");
        std::fs::write(&path, "# nothing here\n// really nothing\n").unwrap();

        let err = SinkFilter::load(&path).unwrap_err();
        assert!(matches!(err, SinkFilterError::Empty { .. }), "got: {err:?}");

        // 有注释也有表达式 → 正常加载。
        std::fs::write(&path, "# ok\n$status == chars(resolved)\n").unwrap();
        let filter = SinkFilter::load(&path).unwrap();
        assert!(filter.matches(&record(vec![DataField::from_chars("status", "resolved")])));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn load_reports_missing_file() {
        let err = SinkFilter::load("/definitely/not/a/sink-filter.cond").unwrap_err();
        assert!(matches!(err, SinkFilterError::Io { .. }));
    }

    #[test]
    fn load_rejects_empty_and_invalid_files() {
        let dir = std::env::temp_dir().join(format!("wp-sink-filter-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let empty = dir.join("empty.cond");
        std::fs::write(&empty, "   \n\t").unwrap();
        let err = SinkFilter::load(&empty).unwrap_err();
        assert!(matches!(err, SinkFilterError::Empty { .. }));

        let bad = dir.join("bad.cond");
        std::fs::write(&bad, "$status ==").unwrap();
        let err = SinkFilter::load(&bad).unwrap_err();
        match err {
            SinkFilterError::Parse { detail } => {
                assert!(
                    detail.contains("bad.cond"),
                    "detail should name the file: {detail}"
                );
            }
            other => panic!("expected Parse error, got {other:?}"),
        }

        let good = dir.join("good.cond");
        std::fs::write(&good, "$status == chars(resolved)\n").unwrap();
        let filter = SinkFilter::load(&good).unwrap();
        assert!(filter.matches(&record(vec![DataField::from_chars("status", "resolved")])));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn display_round_trips_the_expression() {
        let filter = SinkFilter::parse("$status == chars(resolved)").unwrap();
        assert_eq!(filter.to_string(), filter.expression().to_string());
    }
}
