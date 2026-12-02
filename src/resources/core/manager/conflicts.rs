//! Route/index conflict detection shared by the daemon loader and the offline
//! `wparse check` command.
//!
//! Everything here is read-only: it inspects the route groups loaded by
//! [`super::loading`] and the indexes already built by
//! `update_sink_rule_index` / `update_sink_mdl_index`. Keeping the detection in
//! the resource layer means the facade (and any future frontend) never reaches
//! into `ResManager` internals, and the daemon and the checker share one
//! verdict.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use wp_specs::WildArray;

use super::loading::LoadedSinkGroup;
use super::res_manager::ResManager;
use crate::resources::ModelName;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum MatcherKind {
    Oml,
    Rule,
}

impl MatcherKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Oml => "oml",
            Self::Rule => "rule",
        }
    }

    fn matchers(self, group: &LoadedSinkGroup) -> &WildArray {
        match self {
            Self::Oml => &group.oml_matchers,
            Self::Rule => &group.rule_matchers,
        }
    }
}

/// One matcher string bound by more than one route group.
#[derive(Debug, Clone)]
pub(crate) struct DuplicateMatcher {
    pub kind: MatcherKind,
    pub matcher: String,
    pub groups: Vec<(String, Option<PathBuf>)>,
}

/// One `sink_group.name` declared by more than one route file.
#[derive(Debug, Clone)]
pub(crate) struct DuplicateGroupName {
    pub name: String,
    pub origins: Vec<Option<PathBuf>>,
}

/// One OML item matched by equal-length `oml` matchers in several groups.
///
/// Longer matchers win deterministically; equal-length ties depend on load
/// order, so they are reported instead of silently picking a winner.
#[derive(Debug, Clone)]
pub(crate) struct BindingConflict {
    pub model: String,
    pub matcher: String,
    pub groups: Vec<String>,
}

/// A matcher that can never fire (inert binding).
#[derive(Debug, Clone)]
pub(crate) struct UnmatchedBinding {
    pub kind: MatcherKind,
    pub matcher: String,
    pub group: String,
}

/// Find matcher strings bound by two or more `sink_group`s.
///
/// Matchers are compared by their normalized `WildMatch` text, so `a**b` and
/// `a*b` collide, and `*` twice is a duplicate while `*` plus a concrete model
/// name is not.
pub(crate) fn find_duplicate_matchers(groups: &[LoadedSinkGroup]) -> Vec<DuplicateMatcher> {
    let mut out = Vec::new();
    for kind in [MatcherKind::Oml, MatcherKind::Rule] {
        let mut by_matcher: BTreeMap<String, BTreeMap<String, Option<PathBuf>>> = BTreeMap::new();
        for group in groups {
            for matcher in kind.matchers(group).as_ref() {
                by_matcher
                    .entry(matcher.to_string())
                    .or_default()
                    .insert(group.name.clone(), group.origin.clone());
            }
        }
        for (matcher, by_group) in by_matcher {
            if by_group.len() < 2 {
                continue;
            }
            out.push(DuplicateMatcher {
                kind,
                matcher,
                groups: by_group.into_iter().collect(),
            });
        }
    }
    out
}

/// Group names that appear on more than one route group.
///
/// A `sink_group.name` is the `SinkID` used by the rule/model indexes and the
/// route table, so duplicated names merge routing and OML state.
pub(crate) fn find_duplicate_group_names(groups: &[LoadedSinkGroup]) -> Vec<DuplicateGroupName> {
    let mut by_name: BTreeMap<String, Vec<Option<PathBuf>>> = BTreeMap::new();
    for group in groups {
        by_name
            .entry(group.name.clone())
            .or_default()
            .push(group.origin.clone());
    }
    by_name
        .into_iter()
        .filter(|(_, origins)| origins.len() > 1)
        .map(|(name, origins)| DuplicateGroupName { name, origins })
        .collect()
}

/// Find OML items selected by equal-length matchers in more than one group.
///
/// A strictly longer matcher wins deterministically; equal-length ties would
/// otherwise depend on load order, so they are reported instead of silently
/// picking a winner.
pub(crate) fn find_binding_conflicts(
    res: &ResManager,
    groups: &[LoadedSinkGroup],
) -> Vec<BindingConflict> {
    let mut issues = Vec::new();
    let mut reported: BTreeSet<String> = BTreeSet::new();

    for item in res.name_mdl_res.keys() {
        let set = res.item_set.get(item).unwrap_or(item);
        // Collect every group whose `oml` matcher selects this item (or its set).
        let mut hits: Vec<(&str, String, usize)> = Vec::new();
        for group in groups {
            for matcher in group.oml_matchers.as_ref() {
                if matcher.matches(item.0.as_str()) || matcher.matches(set.0.as_str()) {
                    let text = matcher.to_string();
                    let len = text.len();
                    hits.push((group.name.as_str(), text, len));
                }
            }
        }
        if hits.len() < 2 {
            continue;
        }

        // A strictly longer matcher wins deterministically (e.g. `*` vs `nginx`).
        let Some(max_len) = hits.iter().map(|hit| hit.2).max() else {
            continue;
        };
        let winners: Vec<&(&str, String, usize)> =
            hits.iter().filter(|hit| hit.2 == max_len).collect();
        if winners.len() < 2 {
            continue;
        }
        // The same matcher string in two groups is reported as a duplicate matcher.
        let distinct: BTreeSet<&str> = winners.iter().map(|hit| hit.1.as_str()).collect();
        if distinct.len() < 2 {
            continue;
        }
        // Two matchers of one group cannot conflict with each other.
        let distinct_groups: BTreeSet<&str> = winners.iter().map(|hit| hit.0).collect();
        if distinct_groups.len() < 2 {
            continue;
        }
        if !reported.insert(item.0.clone()) {
            continue;
        }
        issues.push(BindingConflict {
            model: item.0.clone(),
            matcher: winners
                .iter()
                .map(|hit| hit.1.clone())
                .collect::<Vec<_>>()
                .join(" | "),
            groups: winners.iter().map(|hit| hit.0.to_string()).collect(),
        });
    }
    issues
}

/// An item that ended up owned by more than one sink_group.
#[derive(Debug, Clone)]
pub(crate) struct SplitSet {
    pub set: String,
    pub item: String,
    pub sinks: Vec<String>,
}

/// Find items owned by more than one sink_group after the longest-match pass.
///
/// Splitting *different* items of one set across groups is supported
/// (`oml = ["set.a"]` in one group, `oml = ["set.b"]` in another). What must not
/// happen is the same item being delivered to two groups.
pub(crate) fn find_split_sets(res: &ResManager) -> Vec<SplitSet> {
    let mut owners: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (sink, items) in res.sink_mdl_relation.iter() {
        for item in items {
            owners
                .entry(item.0.clone())
                .or_default()
                .insert(sink.0.clone());
        }
    }
    owners
        .into_iter()
        .filter(|(_, sinks)| sinks.len() > 1)
        .map(|(item, sinks)| {
            let set = res
                .item_set
                .get(&ModelName::from(item.as_str()))
                .map(|set| set.0.clone())
                .unwrap_or_else(|| item.clone());
            SplitSet {
                set,
                item,
                sinks: sinks.into_iter().collect(),
            }
        })
        .collect()
}

/// Find `oml`/`rule` matchers that match no loaded model/rule.
pub(crate) fn find_unmatched_bindings(
    res: &ResManager,
    groups: &[LoadedSinkGroup],
) -> Vec<UnmatchedBinding> {
    let rule_keys: Vec<&String> = res
        .wpl_index()
        .as_ref()
        .map(|idx| idx.rule_key().iter().collect())
        .unwrap_or_default();
    // `oml` matcher 既可命中 set 名，也可命中限定 item 名。
    let mut model_names: BTreeSet<&str> = res
        .name_mdl_res
        .keys()
        .map(|name| name.0.as_str())
        .collect();
    model_names.extend(res.set_res.keys().map(|name| name.0.as_str()));

    let mut out = Vec::new();
    let mut seen: BTreeSet<(String, MatcherKind, String)> = BTreeSet::new();
    for group in groups {
        for kind in [MatcherKind::Oml, MatcherKind::Rule] {
            for matcher in kind.matchers(group).as_ref() {
                let matched = match kind {
                    MatcherKind::Oml => model_names.iter().any(|name| matcher.matches(name)),
                    MatcherKind::Rule => rule_keys.iter().any(|key| matcher.matches(key.as_str())),
                };
                if matched {
                    continue;
                }
                let text = matcher.to_string();
                if !seen.insert((group.name.clone(), kind, text.clone())) {
                    continue;
                }
                out.push(UnmatchedBinding {
                    kind,
                    matcher: text,
                    group: group.name.clone(),
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group_with(name: &str, oml: &[&str], rule: &[&str]) -> LoadedSinkGroup {
        LoadedSinkGroup {
            name: name.to_string(),
            origin: None,
            oml_matchers: WildArray::new1(oml.to_vec()),
            rule_matchers: WildArray::new1(rule.to_vec()),
        }
    }

    fn group(name: &str, oml: &[&str]) -> LoadedSinkGroup {
        group_with(name, oml, &[])
    }

    #[test]
    fn duplicate_star_is_detected_across_groups() {
        let groups = vec![group("a", &["*"]), group("b", &["*"])];
        let dups = find_duplicate_matchers(&groups);
        assert_eq!(dups.len(), 1);
        assert_eq!(dups[0].kind, MatcherKind::Oml);
        assert_eq!(dups[0].matcher, "*");
        assert_eq!(dups[0].groups.len(), 2);
    }

    #[test]
    fn star_plus_concrete_is_not_a_duplicate() {
        let groups = vec![group("a", &["*"]), group("b", &["nginx"])];
        assert!(find_duplicate_matchers(&groups).is_empty());
    }

    #[test]
    fn duplicate_rule_matcher_is_detected() {
        let groups = vec![
            group_with("a", &[], &["/nginx/*"]),
            group_with("b", &[], &["/nginx/*"]),
        ];
        let dups = find_duplicate_matchers(&groups);
        assert_eq!(dups.len(), 1);
        assert_eq!(dups[0].kind, MatcherKind::Rule);
        assert_eq!(dups[0].matcher, "/nginx/*");
    }

    #[test]
    fn overlapping_equal_length_matchers_are_not_string_duplicates() {
        let groups = vec![group("a", &["ngin?"]), group("b", &["n?inx"])];
        assert!(find_duplicate_matchers(&groups).is_empty());
    }

    #[test]
    fn duplicate_group_names_are_detected() {
        let groups = vec![group("dup", &["nginx"]), group("dup", &["other"])];
        let dups = find_duplicate_group_names(&groups);
        assert_eq!(dups.len(), 1);
        assert_eq!(dups[0].name, "dup");
        assert_eq!(dups[0].origins.len(), 2);
    }
}
