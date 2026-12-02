use std::{
    collections::HashMap,
    fmt::{Display, Formatter},
};

use derive_getters::Getters;

use crate::resources::SinkID;

use super::{IndexDisplay, RuleIndexSet, RuleKey};

/// One `rule -> sink_group` binding.
///
/// A rule may be bound to several groups when the owning OML set distributes its
/// items across groups (`oml = ["set.a"]` in one group, `oml = ["set.b"]` in
/// another). Bindings derived from a group's `oml` matcher are marked
/// `from_oml = true`; explicit `rule` matchers keep the legacy single-owner
/// semantics (longest matcher wins).
#[derive(Clone, Debug)]
pub struct RuleSinkBinding {
    pub sink: SinkID,
    pub matcher: String,
    pub from_oml: bool,
}

#[derive(Default)]
pub struct SinkRuleMapping(HashMap<SinkID, RuleIndexSet>);
#[derive(Getters, Default)]
pub struct SinkRuleRegistry {
    rule_sink_idx: HashMap<RuleKey, Vec<RuleSinkBinding>>,
    sink_rule_relation: SinkRuleMapping,
}

impl Display for SinkRuleMapping {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        for (k, v) in &self.0 {
            writeln!(f, "{:<50} : {} ", k, IndexDisplay::new(v))?;
        }
        Ok(())
    }
}

impl SinkRuleMapping {
    fn update(&mut self, sink_name: &SinkID, rule_key: &str) {
        if let Some(idx) = self.0.get_mut(sink_name) {
            idx.insert(RuleKey::from(rule_key));
        } else {
            let mut idx = RuleIndexSet::default();
            idx.insert(RuleKey::from(rule_key));
            self.0.insert(sink_name.clone(), idx);
        }
    }
    fn remove(&mut self, sink_name: &SinkID, rule_key: &str) {
        if let Some(idx) = self.0.get_mut(sink_name) {
            idx.remove(&RuleKey::from(rule_key));
        }
    }
}

impl Display for SinkRuleRegistry {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "--- rule_sink( wpl_rule ,sink_name ) --- ")?;
        for (k, bindings) in &self.rule_sink_idx {
            let owners = bindings
                .iter()
                .map(|b| format!("({:30},{})", b.sink, b.matcher))
                .collect::<Vec<_>>()
                .join(" ");
            writeln!(f, "{:<50} : {} ", k, owners)?;
        }
        writeln!(f)?;

        writeln!(f, "--- sink_rule_relation( sink_name, rule_name) --- ")?;
        writeln!(f, "{} ", self.sink_rule_relation)?;
        Ok(())
    }
}
impl SinkRuleRegistry {
    /// Bind a rule through an explicit `rule` matcher.
    ///
    /// Keeps the legacy single-owner behaviour: when several groups match the
    /// same rule explicitly, the longest matcher wins (ties keep the first).
    pub fn update(&mut self, sink_name: &SinkID, rule_key: &str, matcher: &str) {
        let bindings = self
            .rule_sink_idx
            .entry(RuleKey::from(rule_key))
            .or_default();
        if let Some(existing) = bindings.iter_mut().find(|b| !b.from_oml) {
            if matcher.len() > existing.matcher.len() {
                let old_sink = existing.sink.clone();
                existing.sink = sink_name.clone();
                existing.matcher = matcher.to_string();
                self.sink_rule_relation.remove(&old_sink, rule_key);
                self.sink_rule_relation.update(sink_name, rule_key);
            }
            return;
        }
        bindings.push(RuleSinkBinding {
            sink: sink_name.clone(),
            matcher: matcher.to_string(),
            from_oml: false,
        });
        self.sink_rule_relation.update(sink_name, rule_key);
    }

    /// Bind a rule to a group that actually owns at least one matching item.
    ///
    /// Unlike [`SinkRuleRegistry::update`] this allows several groups per rule:
    /// one OML set may project different items into different groups.
    pub fn add_oml_owner(&mut self, sink_name: &SinkID, rule_key: &str, matcher: &str) {
        let bindings = self
            .rule_sink_idx
            .entry(RuleKey::from(rule_key))
            .or_default();
        if let Some(existing) = bindings.iter_mut().find(|b| &b.sink == sink_name) {
            if existing.from_oml && matcher.len() > existing.matcher.len() {
                existing.matcher = matcher.to_string();
            }
            return;
        }
        bindings.push(RuleSinkBinding {
            sink: sink_name.clone(),
            matcher: matcher.to_string(),
            from_oml: true,
        });
        self.sink_rule_relation.update(sink_name, rule_key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bindings<'a>(reg: &'a SinkRuleRegistry, rule: &str) -> &'a Vec<RuleSinkBinding> {
        reg.rule_sink_idx()
            .get(&RuleKey::from(rule))
            .expect("rule should be bound")
    }

    #[test]
    fn oml_owners_accumulate_per_group() {
        let mut reg = SinkRuleRegistry::default();
        let a = SinkID::from("a");
        let b = SinkID::from("b");

        reg.add_oml_owner(&a, "pkg/rule", "set.a");
        reg.add_oml_owner(&b, "pkg/rule", "set.b");

        let bound = bindings(&reg, "pkg/rule");
        assert_eq!(bound.len(), 2);
        assert!(bound.iter().any(|x| x.sink == a && x.from_oml));
        assert!(bound.iter().any(|x| x.sink == b && x.from_oml));
    }

    #[test]
    fn repeated_oml_owner_does_not_duplicate() {
        let mut reg = SinkRuleRegistry::default();
        let a = SinkID::from("a");

        reg.add_oml_owner(&a, "pkg/rule", "set");
        reg.add_oml_owner(&a, "pkg/rule", "set.a");

        let bound = bindings(&reg, "pkg/rule");
        assert_eq!(bound.len(), 1);
        assert_eq!(bound[0].matcher, "set.a");
    }

    #[test]
    fn explicit_and_oml_bindings_coexist() {
        let mut reg = SinkRuleRegistry::default();
        let a = SinkID::from("a");
        let b = SinkID::from("b");

        reg.update(&a, "pkg/rule", "/pkg/*");
        reg.add_oml_owner(&b, "pkg/rule", "set.x");

        let bound = bindings(&reg, "pkg/rule");
        assert_eq!(bound.len(), 2);
        assert!(bound.iter().any(|x| x.sink == a && !x.from_oml));
        assert!(bound.iter().any(|x| x.sink == b && x.from_oml));
    }

    #[test]
    fn oml_owner_does_not_duplicate_explicit_binding() {
        let mut reg = SinkRuleRegistry::default();
        let a = SinkID::from("a");

        reg.update(&a, "pkg/rule", "/pkg/*");
        reg.add_oml_owner(&a, "pkg/rule", "set.x");

        let bound = bindings(&reg, "pkg/rule");
        assert_eq!(bound.len(), 1);
        assert!(!bound[0].from_oml);
        assert_eq!(bound[0].matcher, "/pkg/*");
    }

    #[test]
    fn explicit_rule_matcher_keeps_single_owner() {
        let mut reg = SinkRuleRegistry::default();
        let a = SinkID::from("a");
        let b = SinkID::from("b");

        reg.update(&a, "pkg/rule", "/pkg/*");
        reg.update(&b, "pkg/rule", "/pkg/rule");

        let bound = bindings(&reg, "pkg/rule");
        assert_eq!(bound.len(), 1);
        assert_eq!(bound[0].sink, b);
        assert!(!bound[0].from_oml);
    }
}
