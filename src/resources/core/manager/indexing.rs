use crate::core::parser::SpaceIndex;
use crate::resources::SinkID;
use wp_conf::structure::SinkRouteConf;

use super::res_manager::ResManager;

impl ResManager {
    pub(crate) fn update_sink_mdl_index(&mut self, conf: &SinkRouteConf) {
        let group_conf = &conf.sink_group;
        let find_sink_name = SinkID::from(group_conf.name());

        for mdl_matcher in group_conf.oml().as_ref() {
            let matcher_str = mdl_matcher.to_string();
            // matcher 既可命中 set 名（选中全部 item），也可命中限定 item 名。
            let candidates: Vec<crate::resources::ModelName> = self
                .name_mdl_res
                .keys()
                .filter(|item_name| {
                    let set_name = self.item_set.get(*item_name).unwrap_or(*item_name);
                    mdl_matcher.matches(item_name.0.as_str())
                        || mdl_matcher.matches(set_name.0.as_str())
                })
                .cloned()
                .collect();

            for mdl_name in candidates {
                info_ctrl!("update_sink_mdl_index, match oml {}", mdl_name.0.as_str());
                if let Some((old_sink_name, matcher)) = self.mdl_sink_map.get_mut(&mdl_name) {
                    if matcher_str.len() < matcher.len() {
                        continue;
                    }
                    self.sink_mdl_relation
                        .disassociate_mdl(old_sink_name, &mdl_name);
                    self.sink_mdl_relation
                        .associate_model(&find_sink_name, mdl_name.clone());
                    *old_sink_name = find_sink_name.clone();
                    *matcher = matcher_str.clone();
                } else {
                    self.mdl_sink_map.insert(
                        mdl_name.clone(),
                        (find_sink_name.clone(), matcher_str.clone()),
                    );
                    self.sink_mdl_relation
                        .associate_model(&find_sink_name, mdl_name.clone());
                }
            }
        }
    }

    pub(crate) fn update_sink_rule_index(
        &mut self,
        wpl_index: &SpaceIndex,
        conf: &mut SinkRouteConf,
    ) {
        let sink_name = SinkID::from(conf.sink_group.name());
        let name_mdl_res = self.name_mdl_res().clone();
        let group_conf = &conf.sink_group;

        for wpl_matcher in group_conf.rule.as_ref() {
            for rule_key in wpl_index.rule_key() {
                if wpl_matcher.matches(rule_key) {
                    self.rule_sink_db.update(
                        &sink_name,
                        rule_key,
                        wpl_matcher.to_string().as_str(),
                    );
                }
            }
        }
        for mdl_matcher in group_conf.oml().as_ref() {
            let matcher_str = mdl_matcher.to_string();
            for rule_key in wpl_index.rule_key() {
                for (name, mdl) in &name_mdl_res {
                    let set_name = self.item_set.get(name).unwrap_or(name);
                    let selected = mdl_matcher.matches(name.0.as_str())
                        || mdl_matcher.matches(set_name.0.as_str());
                    if selected && mdl.is_match(rule_key) {
                        debug_ctrl!("{} match oml {}", rule_key, name.0.as_str());
                        self.rule_sink_db
                            .update(&sink_name, rule_key, matcher_str.as_str());
                    }
                }
            }
        }
    }
}
