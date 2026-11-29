//! 静态审计：找出「字段名看起来是 PII，但该字段整条求值链上没有隐私算子」的目标。
//!
//! 只做提示，不参与解析与运行期行为：`wpadm project check --what oml` 会把结果作为
//! warning 打出来，方便在 CI 里发现「字段名叫 mobile 却忘了脱敏」这类漏配。
//!
//! 判定是**基于字段名**的启发式（不做数据采样），因此只提示不阻断。

use crate::language::{
    BatchEvaluation, EvalExp, ObjModel, PiPeOperation, PipeFun, PreciseEvaluator,
};

/// 一条审计提示。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suspect {
    /// 模型名。
    pub model: String,
    /// 目标字段名。
    pub target: String,
    /// 命中的语义类（`mobile` / `id_card` / `mail` / `credential` …）。
    pub hint: &'static str,
}

/// 字段名关键词 → 语义类。用小写子串匹配，覆盖常见中英写法。
const PII_HINTS: &[(&str, &[&str])] = &[
    (
        "credential",
        &[
            "password",
            "passwd",
            "pwd",
            "secret",
            "token",
            "api_key",
            "apikey",
            "access_key",
            "private_key",
            "credential",
        ],
    ),
    (
        "id_card",
        &[
            "id_card",
            "idcard",
            "id_no",
            "id_number",
            "identity",
            "sfz",
            "身份证",
        ],
    ),
    (
        "mobile",
        &["mobile", "phone", "msisdn", "cellphone", "手机", "电话"],
    ),
    ("mail", &["email", "mail", "邮箱"]),
    ("address", &["address", "addr", "地址", "住址"]),
    (
        "name",
        &[
            "user_name",
            "username",
            "realname",
            "real_name",
            "full_name",
            "姓名",
        ],
    ),
    (
        "ip",
        &[
            "client_ip",
            "remote_addr",
            "src_ip",
            "dst_ip",
            "源ip",
            "目的ip",
        ],
    ),
];

/// 字段名 → 疑似语义类。只认**明确的** PII 命名，避免把 `id`、`name` 这类通用词误报。
pub fn hint_for_field(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    for (hint, keys) in PII_HINTS {
        if keys.iter().any(|k| lower.contains(k)) {
            return Some(hint);
        }
    }
    None
}

/// 单个管道算子的隐私语义：`(op, kind)`。
fn pipe_op(fun: &PipeFun) -> Option<(&'static str, &'static str)> {
    match fun {
        PipeFun::Mask(o) => Some(("mask", o.kind.name())),
        PipeFun::MaskText(o) => Some(("mask_text", o.kind.name())),
        PipeFun::Hash(o) => Some(("hash", o.algo.name())),
        PipeFun::Tokenize(o) => Some(("tokenize", o.algo.name())),
        _ => None,
    }
}

fn ops_of_pipe(pipe: &PiPeOperation) -> Vec<(&'static str, &'static str)> {
    pipe.items().iter().filter_map(pipe_op).collect()
}

/// 该求值链上出现的隐私算子。
pub fn privacy_ops(eval_way: &PreciseEvaluator) -> Vec<(&'static str, &'static str)> {
    match eval_way {
        PreciseEvaluator::Pipe(pipe) => ops_of_pipe(pipe),
        _ => Vec::new(),
    }
}

fn ops_of_batch(eval_way: &BatchEvaluation) -> Vec<(&'static str, &'static str)> {
    match eval_way {
        BatchEvaluation::Pipe(_, funs) => funs.iter().filter_map(pipe_op).collect(),
        BatchEvaluation::Get(_) => Vec::new(),
    }
}

/// 审计一个模型：返回全部「疑似 PII 且没有隐私算子」的目标。
pub fn suspects(model: &ObjModel) -> Vec<Suspect> {
    let model_name = model.name().to_string();
    let mut out = Vec::new();
    for item in model.items() {
        match item {
            EvalExp::Single(single) => {
                if !privacy_ops(single.eval_way()).is_empty() {
                    continue;
                }
                for target in single.target() {
                    push_suspect(&mut out, &model_name, &target.safe_name());
                }
            }
            EvalExp::Batch(batch) => {
                if !ops_of_batch(batch.eval_way()).is_empty() {
                    continue;
                }
                push_suspect(&mut out, &model_name, &batch.target().origin().safe_name());
            }
        }
    }
    out
}

fn push_suspect(out: &mut Vec<Suspect>, model: &str, target: &str) {
    if let Some(hint) = hint_for_field(target) {
        out.push(Suspect {
            model: model.to_string(),
            target: target.to_string(),
            hint,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(oml: &str) -> ObjModel {
        let mut data: &str = oml;
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime")
            .block_on(crate::parser::oml_parse_raw(&mut data))
            .expect("oml parse")
    }

    #[test]
    fn hint_matches_common_naming() {
        assert_eq!(hint_for_field("mobile"), Some("mobile"));
        assert_eq!(hint_for_field("user_phone"), Some("mobile"));
        assert_eq!(hint_for_field("ID_CARD"), Some("id_card"));
        assert_eq!(hint_for_field("db_password"), Some("credential"));
        assert_eq!(hint_for_field("client_ip"), Some("ip"));
        assert_eq!(hint_for_field("customer_email"), Some("mail"));
        // 通用词不应误报
        assert_eq!(hint_for_field("id"), None);
        assert_eq!(hint_for_field("name"), None);
        assert_eq!(hint_for_field("event_count"), None);
    }

    #[test]
    fn unmasked_pii_field_is_reported() {
        let model = parse(
            r#"
name : audit_unmasked
---
mobile : chars = read(mobile) ;
count  : int   = read(cnt) ;
"#,
        );
        let found = suspects(&model);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].model, "audit_unmasked");
        assert_eq!(found[0].target, "mobile");
        assert_eq!(found[0].hint, "mobile");
    }

    #[test]
    fn masked_pii_field_is_not_reported() {
        for expr in [
            "mobile : chars = read(mobile) | mask(mobile) ;",
            "mobile : chars = read(mobile) | mask_text(mobile) ;",
            "mobile : chars = read(mobile) | hash(sha256) ;",
            "mobile : chars = read(mobile) | tokenize() ;",
        ] {
            let oml = format!("name : audit_masked\n---\n{expr}\n");
            let model = parse(&oml);
            assert!(
                suspects(&model).is_empty(),
                "should not flag masked expression: {expr}"
            );
        }
    }

    #[test]
    fn batch_pipe_is_checked() {
        let masked = parse(
            r#"
name : audit_batch_masked
---
*_phone : chars = take(phone) | mask(mobile) ;
"#,
        );
        assert!(suspects(&masked).is_empty());

        let unmasked = parse(
            r#"
name : audit_batch_unmasked
---
*_phone : chars = take(phone) ;
"#,
        );
        let found = suspects(&unmasked);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].hint, "mobile");
    }

    #[test]
    fn model_without_pii_is_clean() {
        let model = parse(
            r#"
name : audit_clean
---
status : chars = read(status) ;
count  : int   = read(cnt) ;
"#,
        );
        assert!(suspects(&model).is_empty());
    }
}
