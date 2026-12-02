use std::collections::BTreeMap;
use std::sync::Arc;

use crate::core::parser::ResourceIndexer;
use crate::resources::core::allocator::ParserResAlloc;
use crate::resources::sinks::sink_resources::SinkResUnit;
use crate::resources::utils::{build_global_parser_map, multi_code_ins_parse_units};
use crate::resources::{ModelName, ResolvedSet, RuleKey, SinkID};
use crate::sinks::{SinkGroupAgent, SinkRouteAgent};
use wp_error::RunReason;
use wp_error::run_error::RunResult;
use wp_log::info_ctrl;
use wp_stat::StatReq;

use super::res_manager::ResManager;

impl ParserResAlloc for ResManager {
    fn alloc_parse_res(&self, rule_key: &RuleKey) -> RunResult<Vec<SinkGroupAgent>> {
        info_ctrl!("alloc parse res : wpl rule {}  ", rule_key);
        let mut res = Vec::new();
        let route_agent = self
            .route_agent
            .clone()
            .ok_or(RunReason::validation_error())?;

        if let Some(bindings) = self.rule_sink_db.rule_sink_idx().get(rule_key) {
            for binding in bindings {
                for item in &route_agent.items {
                    if binding.sink == SinkID::from(item.conf().name()) {
                        info_ctrl!(
                            "alloc parse res : rule {}  sink agent: {}",
                            rule_key,
                            item.conf().name()
                        );
                        res.push(item.clone())
                    }
                }
            }
        }
        if res.is_empty() {
            //use default sink
            res.push(
                self.infra_agent
                    .clone()
                    .ok_or(RunReason::validation_error())?
                    .default()
                    .clone(),
            );
        }
        Ok(res)
    }
}

impl ResManager {
    pub async fn alloc_sink_res(&self, sink_name: &SinkID) -> RunResult<SinkResUnit> {
        info_ctrl!("alloc sink res : sink {} ", sink_name);
        let mut sink_res = SinkResUnit::default();
        if let Some(sink_mdls) = self.sink_mdl_relation.get(sink_name) {
            // item 限定名 -> 所属 set；按 set 聚合选中的 item 下标。
            let mut by_set: BTreeMap<String, Vec<usize>> = BTreeMap::new();
            for item_name in sink_mdls {
                let Some(set_name) = self.item_set.get(item_name) else {
                    continue;
                };
                let Some(set) = self.set_res.get(set_name) else {
                    continue;
                };
                if let Some(idx) = set
                    .items()
                    .iter()
                    .position(|i| i.model().name().as_str() == item_name.0.as_str())
                {
                    by_set.entry(set_name.0.clone()).or_default().push(idx);
                }
            }
            for (set_name, mut items) in by_set {
                items.sort_unstable();
                let key = ModelName::from(set_name.as_str());
                if let Some(set) = self.set_res.get(&key) {
                    info_ctrl!("alloc sink res : sink {} oml set: {}", sink_name, set_name);
                    sink_res.push_set(ResolvedSet::new(Arc::clone(set), items));
                }
            }
            // PUBLIC_ADM additions 已废弃：不再注入全局 additions 模型
        }
        Ok(sink_res)
    }
}

impl ResManager {
    pub fn ins_engine_res(
        &mut self,
        agent: SinkRouteAgent,
        stat_reqs: Vec<StatReq>,
    ) -> RunResult<()> {
        self.route_agent = Some(agent);
        let wpl_space = self
            .wpl_space
            .clone()
            .ok_or(RunReason::validation_error())?;
        let mut idx_keeper = ResourceIndexer::default();
        let parser_map = build_global_parser_map(&wpl_space.packages)?;
        for wpl_pkg in wpl_space.packages.iter() {
            let mut parsers = multi_code_ins_parse_units(
                self,
                wpl_pkg,
                &mut idx_keeper,
                stat_reqs.clone(),
                &parser_map,
            )?;
            self.parse_units.append(&mut parsers);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facade::test_helpers::SinkTerminal;
    use crate::resources::core::manager::find_split_sets;
    use crate::resources::{ModelName, SinkID};
    use oml::language::{DataModel, OmlSet};
    use std::sync::Arc;
    use wp_conf::structure::{FlexGroup, SinkGroupConf, SinkRouteConf};
    use wp_specs::WildArray;

    async fn sample_set() -> OmlSet {
        let mut code = r#"
name : web_outputs
rule : /nginx/*
---
[[x]]
a : chars = read(a) ;
[[y]]
b : chars = read(b) ;
"#;
        oml::parser::oml_parse_set_raw(&mut code)
            .await
            .expect("parse set")
    }

    async fn sample_res() -> ResManager {
        let set = sample_set().await;
        let set_name = ModelName::from(set.name().as_str());
        let mut res = ResManager::default();
        for item in set.items() {
            let item_name = ModelName::from(item.model().name().as_str());
            res.item_set.insert(item_name.clone(), set_name.clone());
            res.name_mdl_res
                .insert(item_name, DataModel::Object(item.model().clone()));
        }
        res.set_res.insert(set_name, Arc::new(set));
        res
    }

    // FlexGroup 含私有字段（parallel），跨 crate 无法用 struct update 语法构造，
    // 只能先 Default 再逐字段赋值。
    #[allow(clippy::field_reassign_with_default)]
    fn route_conf(oml: &[&str]) -> SinkRouteConf {
        let mut conf = SinkRouteConf::default();
        conf.sink_group = FlexGroup::default();
        conf.sink_group.name = "g".to_string();
        conf.sink_group.oml = WildArray::new1(oml.to_vec());
        conf
    }

    #[tokio::test(flavor = "current_thread")]
    async fn set_matcher_selects_all_items() {
        let mut res = sample_res().await;
        res.update_sink_mdl_index(&route_conf(&["web_outputs"]));

        let models = res
            .sink_mdl_relation
            .get(&SinkID::from("g"))
            .expect("sink models");
        assert_eq!(models.len(), 2);
        assert!(models.iter().any(|m| m.0 == "web_outputs.x"));
        assert!(models.iter().any(|m| m.0 == "web_outputs.y"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn item_matcher_selects_single_item() {
        let mut res = sample_res().await;
        res.update_sink_mdl_index(&route_conf(&["web_outputs.x"]));

        let models = res
            .sink_mdl_relation
            .get(&SinkID::from("g"))
            .expect("sink models");
        assert_eq!(models.len(), 1);
        assert!(models.iter().any(|m| m.0 == "web_outputs.x"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn alloc_groups_selected_items_by_set() {
        let mut res = sample_res().await;
        res.update_sink_mdl_index(&route_conf(&["web_outputs"]));

        let unit = res
            .alloc_sink_res(&SinkID::from("g"))
            .await
            .expect("alloc sink res");
        assert_eq!(unit.sets().len(), 1);
        let resolved = &unit.sets()[0];
        assert_eq!(resolved.set().name().as_str(), "web_outputs");
        assert_eq!(resolved.items(), &[0, 1]);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rule_bound_to_two_oml_groups_returns_both_agents() {
        let mut res = sample_res().await;
        // set 的两路 item 分属两个 group
        res.sink_mdl_relation
            .associate_model(&SinkID::from("g1"), ModelName::from("web_outputs.x"));
        res.sink_mdl_relation
            .associate_model(&SinkID::from("g2"), ModelName::from("web_outputs.y"));
        res.rule_sink_db
            .add_oml_owner(&SinkID::from("g1"), "/nginx/access", "web_outputs.x");
        res.rule_sink_db
            .add_oml_owner(&SinkID::from("g2"), "/nginx/access", "web_outputs.y");

        let agent = |name: &str| {
            SinkGroupAgent::new(
                SinkGroupConf::Flexi(FlexGroup::test_new(name, "/r")),
                SinkTerminal::null(),
            )
        };
        res.route_agent = Some(SinkRouteAgent::from_items(vec![agent("g1"), agent("g2")]));

        let agents = res
            .alloc_parse_res(&crate::resources::RuleKey::from("/nginx/access"))
            .expect("alloc parse res");
        assert_eq!(agents.len(), 2);
        let names: Vec<String> = agents.iter().map(|a| a.conf().name().clone()).collect();
        assert!(names.contains(&"g1".to_string()));
        assert!(names.contains(&"g2".to_string()));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn same_item_in_two_groups_is_detected() {
        let mut res = sample_res().await;
        res.sink_mdl_relation
            .associate_model(&SinkID::from("a"), ModelName::from("web_outputs.x"));
        res.sink_mdl_relation
            .associate_model(&SinkID::from("b"), ModelName::from("web_outputs.x"));

        let splits = find_split_sets(&res);
        assert_eq!(splits.len(), 1);
        assert_eq!(splits[0].set, "web_outputs");
        assert_eq!(splits[0].item, "web_outputs.x");
        assert_eq!(splits[0].sinks, vec!["a".to_string(), "b".to_string()]);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn different_items_may_go_to_different_groups() {
        let mut res = sample_res().await;
        res.sink_mdl_relation
            .associate_model(&SinkID::from("a"), ModelName::from("web_outputs.x"));
        res.sink_mdl_relation
            .associate_model(&SinkID::from("b"), ModelName::from("web_outputs.y"));

        assert!(find_split_sets(&res).is_empty());
    }
}
