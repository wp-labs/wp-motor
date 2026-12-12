use orion_conf::{
    EnvTomlLoad, ErrorWith, TomlIO,
    error::{ConfIOReason, OrionConfResult},
};
use orion_error::conversion::SourceRawErr;
use orion_variate::{EnvDict, EnvEvaluable};
use serde_derive::{Deserialize, Serialize};
use std::{
    fs::create_dir_all,
    path::{Path, PathBuf},
};
use wp_error::error_handling::RobustnessMode;
use wp_log::conf::LogConf;

use crate::stat::StatConf;

impl EngineConfig {}

#[derive(Default, PartialEq, Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct ProjectRemoteConf {
    #[serde(default, alias = "enable")]
    pub enabled: bool,
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub init_version: String,
    /// HTTP Basic Auth user name. Empty means no authentication. Prefer
    /// `${SEC_WP_GIT_USER}` sourced from `.warp_parse/sec_key.toml`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub username: String,
    /// HTTP Basic Auth password / access token. Never serialized so a config
    /// dump cannot leak it; prefer `${SEC_WP_GIT_TOKEN}` from the protected
    /// sec dictionary, or another `${ENV_VAR}` source.
    #[serde(default, alias = "token", skip_serializing)]
    pub password: String,
    #[serde(default)]
    pub models: Option<RepoGroupConf>,
    #[serde(default)]
    pub infra: Option<RepoGroupConf>,
}

impl std::fmt::Debug for ProjectRemoteConf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let repo = redact_url_userinfo(&self.repo);
        f.debug_struct("ProjectRemoteConf")
            .field("enabled", &self.enabled)
            .field("repo", &repo)
            .field("init_version", &self.init_version)
            .field("username", &self.username)
            .field("password", &redact_secret(&self.password))
            .field("models", &self.models)
            .field("infra", &self.infra)
            .finish()
    }
}

impl EnvEvaluable<ProjectRemoteConf> for ProjectRemoteConf {
    fn env_eval(mut self, dict: &EnvDict) -> ProjectRemoteConf {
        self.repo = self.repo.env_eval(dict);
        self.init_version = self.init_version.env_eval(dict);
        self.username = self.username.env_eval(dict);
        self.password = self.password.env_eval(dict);
        self.models = self.models.map(|m| m.env_eval(dict));
        self.infra = self.infra.map(|i| i.env_eval(dict));
        self
    }
}

#[derive(Default, PartialEq, Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct RepoGroupConf {
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub init_version: String,
    /// Optional per-group credential override.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub username: String,
    /// Optional per-group credential override. Never serialized.
    #[serde(default, alias = "token", skip_serializing)]
    pub password: String,
}

impl std::fmt::Debug for RepoGroupConf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let repo = redact_url_userinfo(&self.repo);
        f.debug_struct("RepoGroupConf")
            .field("repo", &repo)
            .field("init_version", &self.init_version)
            .field("username", &self.username)
            .field("password", &redact_secret(&self.password))
            .finish()
    }
}

impl EnvEvaluable<RepoGroupConf> for RepoGroupConf {
    fn env_eval(mut self, dict: &EnvDict) -> RepoGroupConf {
        self.repo = self.repo.env_eval(dict);
        self.init_version = self.init_version.env_eval(dict);
        self.username = self.username.env_eval(dict);
        self.password = self.password.env_eval(dict);
        self
    }
}

/// Render a secret for `Debug` output without revealing its value.
fn redact_secret(value: &str) -> &'static str {
    if value.is_empty() { "" } else { "<redacted>" }
}

/// Replace HTTP(S) URL user-info with `***` before it reaches `Debug` output.
/// SSH URLs use `user@host` legitimately and are left untouched.
fn redact_url_userinfo(url: &str) -> String {
    let authority_start = if url
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
    {
        8
    } else if url
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
    {
        7
    } else {
        return url.to_string();
    };
    let rest = &url[authority_start..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let Some(at) = authority.rfind('@') else {
        return url.to_string();
    };
    format!(
        "{}***{}",
        &url[..authority_start],
        &url[authority_start + at..]
    )
}

/// Runtime state layout.
///
/// State (pid file, single-instance lock, rule mapping, authority DB and the
/// `project_remote` cache) used to live under a hard-coded `<work_root>/.run`.
/// `state_dir` keeps that layout as the default while letting containerized
/// deployments mount a dedicated state volume, or keep the work root read-only.
#[derive(Debug, PartialEq, Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct RuntimeConf {
    /// State directory; absolute, or relative to the work root.
    #[serde(default = "default_state_dir")]
    pub state_dir: String,
}

impl Default for RuntimeConf {
    fn default() -> Self {
        Self {
            state_dir: default_state_dir(),
        }
    }
}

impl EnvEvaluable<RuntimeConf> for RuntimeConf {
    fn env_eval(mut self, dict: &EnvDict) -> RuntimeConf {
        self.state_dir = self.state_dir.env_eval(dict);
        self
    }
}

#[derive(Debug, Default, PartialEq, Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct AdminApiTlsConf {
    #[serde(default, alias = "enable")]
    pub enabled: bool,
    #[serde(default)]
    pub cert_file: String,
    #[serde(default)]
    pub key_file: String,
}

impl EnvEvaluable<AdminApiTlsConf> for AdminApiTlsConf {
    fn env_eval(mut self, dict: &EnvDict) -> AdminApiTlsConf {
        self.cert_file = self.cert_file.env_eval(dict);
        self.key_file = self.key_file.env_eval(dict);
        self
    }
}

#[derive(Debug, PartialEq, Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct AdminApiAuthConf {
    #[serde(default = "default_admin_api_token_file")]
    pub token_file: String,
}

impl Default for AdminApiAuthConf {
    fn default() -> Self {
        Self {
            token_file: default_admin_api_token_file(),
        }
    }
}

impl EnvEvaluable<AdminApiAuthConf> for AdminApiAuthConf {
    fn env_eval(mut self, dict: &EnvDict) -> AdminApiAuthConf {
        self.token_file = self.token_file.env_eval(dict);
        self
    }
}

#[derive(Debug, PartialEq, Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct AdminApiConf {
    #[serde(default, alias = "enable")]
    pub enabled: bool,
    #[serde(default = "default_admin_api_bind")]
    pub bind: String,
    #[serde(default = "default_admin_api_request_timeout_ms")]
    pub request_timeout_ms: u64,
    #[serde(default = "default_admin_api_max_body_bytes")]
    pub max_body_bytes: usize,
    #[serde(default)]
    pub tls: AdminApiTlsConf,
    #[serde(default)]
    pub auth: AdminApiAuthConf,
}

impl Default for AdminApiConf {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: default_admin_api_bind(),
            request_timeout_ms: default_admin_api_request_timeout_ms(),
            max_body_bytes: default_admin_api_max_body_bytes(),
            tls: AdminApiTlsConf::default(),
            auth: AdminApiAuthConf::default(),
        }
    }
}

impl EnvEvaluable<AdminApiConf> for AdminApiConf {
    fn env_eval(mut self, dict: &EnvDict) -> AdminApiConf {
        self.bind = self.bind.env_eval(dict);
        self.tls = self.tls.env_eval(dict);
        self.auth = self.auth.env_eval(dict);
        self
    }
}

#[derive(Debug, PartialEq, Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct RescueConf {
    #[serde(default = "default_rescue_path")]
    pub path: String,
}

impl Default for RescueConf {
    fn default() -> Self {
        Self {
            path: default_rescue_path(),
        }
    }
}

impl EnvEvaluable<RescueConf> for RescueConf {
    fn env_eval(mut self, dict: &orion_variate::EnvDict) -> RescueConf {
        self.path = self.path.env_eval(dict);
        self
    }
}

#[derive(Debug, PartialEq, Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct ModelsConf {
    #[serde(default = "default_wpl_root")]
    pub wpl: String,
    #[serde(default = "default_oml_root")]
    pub oml: String,
    #[serde(default = "default_knowledge_root")]
    pub knowledge: String,
}

impl EnvEvaluable<ModelsConf> for ModelsConf {
    fn env_eval(mut self, dict: &orion_variate::EnvDict) -> ModelsConf {
        self.wpl = self.wpl.env_eval(dict);
        self.oml = self.oml.env_eval(dict);
        self.knowledge = self.knowledge.env_eval(dict);
        self
    }
}

#[derive(Debug, PartialEq, Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct TopologyConf {
    #[serde(default = "default_sources_root")]
    pub sources: String,
    #[serde(default = "default_sinks_root")]
    pub sinks: String,
}

impl EnvEvaluable<TopologyConf> for TopologyConf {
    fn env_eval(mut self, dict: &orion_variate::EnvDict) -> TopologyConf {
        self.sources = self.sources.env_eval(dict);
        self.sinks = self.sinks.env_eval(dict);
        self
    }
}

#[derive(Debug, PartialEq, Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct PerformanceConf {
    #[serde(default = "default_speed_limit")]
    pub rate_limit_rps: usize,
    #[serde(default = "default_parse_workers")]
    pub parse_workers: usize,
    #[serde(default = "default_reload_timeout_ms")]
    pub reload_timeout_ms: u64,
    #[serde(default = "default_fetch_timeout_ms")]
    pub fetch_timeout_ms: u64,
}
impl Default for PerformanceConf {
    fn default() -> Self {
        Self {
            rate_limit_rps: default_speed_limit(),
            parse_workers: default_parse_workers(),
            reload_timeout_ms: default_reload_timeout_ms(),
            fetch_timeout_ms: default_fetch_timeout_ms(),
        }
    }
}

#[derive(Debug, Default, PartialEq, Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct SemanticConf {
    #[serde(default, alias = "enable")]
    pub enabled: bool,
}

/// Startup/offline validation policy.
///
/// These switches are read by the engine on every start, so a broken binding
/// can fail closed even when an external config sync bypasses a pre-flight
/// `wparse check`. The default block is omitted from serialized configs.
#[derive(Debug, Default, PartialEq, Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct ValidateConf {
    /// Fail startup when the same `oml` matcher is bound by two `sink_group`s.
    ///
    /// A duplicate binding makes the rule index and the model index diverge on
    /// ties, which silently disables the OML stage for the receiving group.
    /// `None` means "not configured" (effective false); the site-local overlay
    /// uses `Some(false)` for an explicit override.
    #[serde(default)]
    pub deny_duplicate_oml: Option<bool>,
}

fn validate_is_default(conf: &ValidateConf) -> bool {
    conf.deny_duplicate_oml.is_none()
}

#[derive(Debug, PartialEq, Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct EngineConfig {
    #[serde(default = "default_version")]
    version: String,
    #[serde(default)]
    robust: RobustnessMode,
    #[serde(default = "default_models_conf")]
    models: ModelsConf,
    #[serde(default = "default_topology_conf")]
    topology: TopologyConf,
    #[serde(default)]
    performance: PerformanceConf,
    #[serde(default)]
    rescue: RescueConf,
    #[serde(default)]
    log_conf: LogConf,
    // 新版：将原 [stat_conf] 改名为 [stat]；字段保持内部名 stat_conf 以兼容调用方
    #[serde(default, rename = "stat")]
    stat_conf: StatConf,
    /// 是否跳过 PARSE 阶段（不启动解析/采集任务）
    #[serde(default)]
    skip_parse: bool,
    /// 是否跳过 SINK 阶段（不启动 sink/infra 任务；若未进一步配置为黑洞，将阻塞在下发边界）
    #[serde(default)]
    skip_sink: bool,
    /// 语义分析功能开关（默认关闭，启用后加载 jieba 分词器和语义词典）
    #[serde(default)]
    semantic: SemanticConf,
    /// 是否为每条事件计算 payload 的 MD5 指纹（wp_event_md5 字段，默认关闭）
    #[serde(default)]
    gen_event_md5: bool,
    /// 远程规则版本更新配置（默认关闭）
    #[serde(default)]
    project_remote: ProjectRemoteConf,
    /// 运行时状态目录（pid/锁/rule_mapping/authority/project_remote 缓存）。
    /// 默认 `.run`（相对 work_root）；默认值不序列化，保证旧引擎仍能加载生成的配置。
    #[serde(default, skip_serializing_if = "runtime_is_default")]
    runtime: RuntimeConf,
    /// Site-local admin API settings live in `wparse.local.toml`; the default
    /// block is omitted from generated `wparse.toml` files so a remote publish
    /// cannot reset the control port.
    #[serde(default, skip_serializing_if = "admin_api_is_default")]
    admin_api: AdminApiConf,
    /// Startup validation policy; the default block is omitted so existing
    /// generated configs stay unchanged.
    #[serde(default, skip_serializing_if = "validate_is_default")]
    validate: ValidateConf,
    /// Legacy sections accepted for compatibility with older project files.
    /// They are intentionally ignored by the current runtime schema.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    general: Option<toml::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    log: Option<toml::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rule: Option<toml::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<toml::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sink: Option<toml::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    oml: Option<toml::Value>,
}

impl EnvEvaluable<EngineConfig> for EngineConfig {
    fn env_eval(mut self, dict: &orion_variate::EnvDict) -> EngineConfig {
        self.models = self.models.env_eval(dict);
        self.topology = self.topology.env_eval(dict);
        self.rescue = self.rescue.env_eval(dict);
        self.project_remote = self.project_remote.env_eval(dict);
        self.runtime = self.runtime.env_eval(dict);
        self.admin_api = self.admin_api.env_eval(dict);
        self
    }
}

// Default values and helper functions
pub fn default_sources_root() -> String {
    "./topology/sources".to_string()
}

pub fn default_version() -> String {
    "1.0".to_string()
}

pub fn default_wpl_root() -> String {
    "./models/wpl".to_string()
}

pub fn default_oml_root() -> String {
    "./models/oml".to_string()
}

pub fn default_knowledge_root() -> String {
    "./models/knowledge".to_string()
}

pub fn default_sinks_root() -> String {
    "./topology/sinks".to_string()
}

pub fn default_rescue_path() -> String {
    "./data/rescue".to_string()
}

pub fn default_parse_workers() -> usize {
    crate::limits::parse_workers()
}

pub fn default_speed_limit() -> usize {
    0
}

pub fn default_reload_timeout_ms() -> u64 {
    10_000
}

pub fn default_fetch_timeout_ms() -> u64 {
    300
}

pub fn default_admin_api_bind() -> String {
    "127.0.0.1:19090".to_string()
}

pub fn default_admin_api_request_timeout_ms() -> u64 {
    15_000
}

pub fn default_admin_api_max_body_bytes() -> usize {
    4096
}

fn admin_api_is_default(conf: &AdminApiConf) -> bool {
    *conf == AdminApiConf::default()
}

fn runtime_is_default(conf: &RuntimeConf) -> bool {
    *conf == RuntimeConf::default()
}

pub fn default_state_dir() -> String {
    crate::state::DEFAULT_STATE_DIR.to_string()
}

pub fn default_admin_api_token_file() -> String {
    "${HOME}/.warp_parse/admin_api.token".to_string()
}

pub fn default_topology_conf() -> TopologyConf {
    TopologyConf {
        sources: default_sources_root(),
        sinks: default_sinks_root(),
    }
}

pub fn default_models_conf() -> ModelsConf {
    ModelsConf {
        wpl: default_wpl_root(),
        oml: default_oml_root(),
        knowledge: default_knowledge_root(),
    }
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            version: default_version(),
            rescue: RescueConf::default(),
            models: default_models_conf(),
            topology: default_topology_conf(),
            performance: PerformanceConf::default(),
            log_conf: LogConf::default(),
            stat_conf: StatConf::default(),
            robust: RobustnessMode::Normal,
            skip_parse: false,
            skip_sink: false,
            semantic: SemanticConf::default(),
            gen_event_md5: false,
            project_remote: ProjectRemoteConf::default(),
            runtime: RuntimeConf::default(),
            admin_api: AdminApiConf::default(),
            validate: ValidateConf::default(),
            general: None,
            log: None,
            rule: None,
            source: None,
            sink: None,
            oml: None,
        }
    }
}

impl EngineConfig {
    pub fn init<P: AsRef<Path>>(_root: P) -> Self {
        Self {
            version: "1.0".to_string(),
            rescue: RescueConf {
                path: default_rescue_path(),
            },
            models: ModelsConf {
                wpl: default_wpl_root(),
                oml: default_oml_root(),
                knowledge: default_knowledge_root(),
                // Use pluralized roots for sources/sinks; legacy single forms are no longer default
            },
            topology: TopologyConf {
                sources: default_sources_root(),
                sinks: default_sinks_root(),
            },
            performance: PerformanceConf::default(),
            log_conf: LogConf::default(),
            stat_conf: StatConf::default(),
            robust: RobustnessMode::Normal,
            skip_parse: false,
            skip_sink: false,
            semantic: SemanticConf::default(),
            gen_event_md5: false,
            project_remote: ProjectRemoteConf::default(),
            runtime: RuntimeConf::default(),
            admin_api: AdminApiConf::default(),
            validate: ValidateConf::default(),
            general: None,
            log: None,
            rule: None,
            source: None,
            sink: None,
            oml: None,
        }
    }

    // Accessors for config fields (prefer using these over direct fields)
    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn src_root(&self) -> &str {
        self.topology.sources.as_str()
    }

    pub fn wpl_root(&self) -> &str {
        self.models.wpl.as_str()
    }

    pub fn oml_root(&self) -> &str {
        self.models.oml.as_str()
    }

    pub fn knowledge_root(&self) -> &str {
        self.models.knowledge.as_str()
    }

    pub fn sinks_root(&self) -> &str {
        self.topology.sinks.as_str()
    }

    pub fn robust(&self) -> &RobustnessMode {
        &self.robust
    }

    pub fn parallel(&self) -> usize {
        self.performance.parse_workers
    }

    pub fn speed_limit(&self) -> usize {
        self.performance.rate_limit_rps
    }

    pub fn reload_timeout_ms(&self) -> u64 {
        self.performance.reload_timeout_ms
    }

    pub fn fetch_timeout_ms(&self) -> u64 {
        self.performance.fetch_timeout_ms
    }

    pub fn stat_conf(&self) -> &StatConf {
        &self.stat_conf
    }

    pub fn rule_root(&self) -> &str {
        self.wpl_root()
    }

    // Additional methods that were in the original EngineConfig
    pub fn rescue_root(&self) -> &str {
        &self.rescue.path
    }

    pub fn log_conf(&self) -> &LogConf {
        &self.log_conf
    }

    // 新增阶段控制开关
    pub fn skip_parse(&self) -> bool {
        self.skip_parse
    }
    pub fn skip_sink(&self) -> bool {
        self.skip_sink
    }

    pub fn semantic(&self) -> &SemanticConf {
        &self.semantic
    }

    pub fn gen_event_md5(&self) -> bool {
        self.gen_event_md5
    }

    pub fn project_remote(&self) -> &ProjectRemoteConf {
        &self.project_remote
    }

    pub fn runtime(&self) -> &RuntimeConf {
        &self.runtime
    }

    /// Configured state directory (may still be relative before
    /// `conf_absolutize`).
    pub fn runtime_state_dir(&self) -> &str {
        self.runtime.state_dir.as_str()
    }

    pub fn admin_api(&self) -> &AdminApiConf {
        &self.admin_api
    }

    pub fn validate_conf(&self) -> &ValidateConf {
        &self.validate
    }

    /// Effective fail-closed switch (`false` when unset).
    pub fn deny_duplicate_oml(&self) -> bool {
        self.validate.deny_duplicate_oml.unwrap_or(false)
    }

    /// Override the startup fail-closed switch (used by the site-local overlay).
    pub fn set_deny_duplicate_oml(&mut self, deny: bool) {
        self.validate.deny_duplicate_oml = Some(deny);
    }

    pub fn src_conf_of(&self, file_name: &str) -> String {
        format!("{}/{}", self.src_root(), file_name)
    }

    pub fn conf_absolutize<P: AsRef<Path>>(mut self, work_root: P) -> Self {
        let abs_work_root = work_root.as_ref();
        self.models.wpl = resolve_engine_path(self.models.wpl.as_str(), abs_work_root);
        self.models.oml = resolve_engine_path(self.models.oml.as_str(), abs_work_root);
        self.models.knowledge = resolve_engine_path(self.models.knowledge.as_str(), abs_work_root);
        self.topology.sources = resolve_engine_path(self.topology.sources.as_str(), abs_work_root);
        self.topology.sinks = resolve_engine_path(self.topology.sinks.as_str(), abs_work_root);
        self.rescue.path = resolve_engine_path(self.rescue.path.as_str(), abs_work_root);
        if !self.admin_api.tls.cert_file.is_empty() {
            self.admin_api.tls.cert_file =
                resolve_engine_path(self.admin_api.tls.cert_file.as_str(), abs_work_root);
        }
        if !self.admin_api.tls.key_file.is_empty() {
            self.admin_api.tls.key_file =
                resolve_engine_path(self.admin_api.tls.key_file.as_str(), abs_work_root);
        }
        if !self.admin_api.auth.token_file.is_empty() {
            self.admin_api.auth.token_file =
                resolve_engine_path(self.admin_api.auth.token_file.as_str(), abs_work_root);
        }
        if !self.runtime.state_dir.trim().is_empty() {
            self.runtime.state_dir =
                resolve_engine_path(self.runtime.state_dir.as_str(), abs_work_root);
        }
        self
    }

    pub fn load_or_init<P: AsRef<Path>>(work_root: P, dict: &EnvDict) -> OrionConfResult<Self> {
        use crate::constants::ENGINE_CONF_FILE;
        let engine_conf_path = work_root.as_ref().join("conf").join(ENGINE_CONF_FILE);
        if engine_conf_path.exists() {
            EngineConfig::env_load_toml(&engine_conf_path, dict)
        } else {
            if let Some(parent) = engine_conf_path.parent() {
                create_dir_all(parent)
                    .source_raw_err(ConfIOReason::resource_error(), "create engine conf dir")
                    .doing("create path")
                    .with_context(parent)?;
            }
            let conf = EngineConfig::init(&work_root);
            conf.save_toml(&engine_conf_path)?;
            Ok(conf)
        }
    }
    pub fn load<P: AsRef<Path>>(work_root: P, dict: &EnvDict) -> OrionConfResult<Self> {
        use crate::constants::ENGINE_CONF_FILE;
        let engine_conf_path = work_root.as_ref().join("conf").join(ENGINE_CONF_FILE);
        EngineConfig::env_load_toml(&engine_conf_path, dict)
            .doing("load engine config")
            .with_context(ENGINE_CONF_FILE)
    }

    // Add a gen_default method for StatConf compatibility
    pub fn gen_default(&self) -> StatConf {
        StatConf::default()
    }

    // Backward compatibility method
    pub fn sink_root(&self) -> &str {
        self.sinks_root()
    }

    // Add a setter for rule_root if needed
    pub fn set_rule_root(&mut self, _root: String) {
        // This is a no-op since the rule_root is derived from wpl_root
        // The method is kept for compatibility
    }
}

fn resolve_engine_path(value: &str, abs_work_root: &Path) -> String {
    let path = Path::new(value);
    if path.is_absolute() {
        return value.to_string();
    }

    // 拼接路径并规范化，去掉 ./ 和 ../ 等组件
    let joined = abs_work_root.join(path);
    normalize_path(&joined)
}

/// 规范化路径，去掉 . 和 .. 组件
fn normalize_path(path: &Path) -> String {
    let mut components = Vec::new();

    for component in path.components() {
        match component {
            std::path::Component::CurDir => {
                // 跳过 "." 组件
            }
            std::path::Component::ParentDir => {
                // ".." 组件：弹出上一个组件（如果存在且不是根）
                if !components.is_empty() {
                    components.pop();
                }
            }
            _ => {
                // 正常组件（根、前缀、普通路径）
                components.push(component);
            }
        }
    }

    // 重新组装路径
    let mut result = PathBuf::new();
    for component in components {
        result.push(component);
    }
    result.to_string_lossy().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, OnceLock};

    fn home_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    struct HomeOverride {
        original: Option<std::ffi::OsString>,
    }

    impl HomeOverride {
        fn new(home: &Path) -> Self {
            let original = std::env::var_os("HOME");
            unsafe {
                std::env::set_var("HOME", home);
            }
            Self { original }
        }
    }

    impl Drop for HomeOverride {
        fn drop(&mut self) {
            match &self.original {
                Some(home) => unsafe {
                    std::env::set_var("HOME", home);
                },
                None => unsafe {
                    std::env::remove_var("HOME");
                },
            }
        }
    }

    #[test]
    fn test_normalize_path_removes_current_dir() {
        let path = Path::new("/foo/./bar/./baz");
        assert_eq!(normalize_path(path), "/foo/bar/baz");
    }

    #[test]
    fn test_normalize_path_removes_parent_dir() {
        let path = Path::new("/foo/bar/../baz");
        assert_eq!(normalize_path(path), "/foo/baz");
    }

    #[test]
    fn test_normalize_path_complex() {
        let path = Path::new("/foo/./bar/../baz/./qux/../quux");
        assert_eq!(normalize_path(path), "/foo/baz/quux");
    }

    #[test]
    fn test_normalize_path_multiple_current_dirs() {
        let path = Path::new("/foo/././bar/././baz");
        assert_eq!(normalize_path(path), "/foo/bar/baz");
    }

    #[test]
    fn test_normalize_path_already_normalized() {
        let path = Path::new("/foo/bar/baz");
        assert_eq!(normalize_path(path), "/foo/bar/baz");
    }

    #[test]
    fn test_resolve_engine_path_with_current_dir() {
        let work_root = Path::new("/work");
        let result = resolve_engine_path("./topology/sinks", work_root);
        assert_eq!(result, "/work/topology/sinks");
    }

    #[test]
    fn test_resolve_engine_path_absolute() {
        let work_root = Path::new("/work");
        let result = resolve_engine_path("/absolute/path", work_root);
        assert_eq!(result, "/absolute/path");
    }

    #[test]
    fn test_semantic_conf_accepts_enabled_key() {
        let conf: EngineConfig = toml::from_str(
            r#"
            [semantic]
            enabled = true
            "#,
        )
        .expect("parse config with semantic.enabled");
        assert!(conf.semantic().enabled);
    }

    #[test]
    fn test_semantic_conf_accepts_legacy_enable_key() {
        let conf: EngineConfig = toml::from_str(
            r#"
            [semantic]
            enable = true
            "#,
        )
        .expect("parse config with semantic.enable");
        assert!(conf.semantic().enabled);
    }

    #[test]
    fn test_engine_config_rejects_removed_privacy_section() {
        let err = toml::from_str::<EngineConfig>(
            r#"
            [privacy]
            default_salt = "pii_salt"
            "#,
        )
        .expect_err("[privacy] should no longer be accepted")
        .to_string();
        assert!(err.contains("unknown field"));
        assert!(err.contains("privacy"));
    }

    #[test]
    fn test_engine_config_rejects_unknown_top_level_field() {
        let err = toml::from_str::<EngineConfig>(
            r#"
            versoin = "1.0"
            "#,
        )
        .expect_err("unknown top-level fields should fail")
        .to_string();
        assert!(err.contains("unknown field"));
        assert!(err.contains("versoin"));
    }

    #[test]
    fn test_engine_config_accepts_legacy_sections() {
        let conf = toml::from_str::<EngineConfig>(
            r#"
            [general]
            work_root = "."

            [log]
            level = "info"

            [rule]
            root = "./models/wpl"

            [source]
            root = "./topology/sources"

            [sink]
            root = "./models/sinks"

            [oml]
            root = "./models/oml"
            "#,
        )
        .expect("known legacy sections should remain loadable");
        assert_eq!(conf.sink_root(), default_sinks_root());
    }

    #[test]
    fn test_engine_config_rejects_unknown_nested_field() {
        let err = toml::from_str::<EngineConfig>(
            r#"
            [performance]
            parse_worker = 4
            "#,
        )
        .expect_err("unknown nested fields should fail")
        .to_string();
        assert!(err.contains("unknown field"));
        assert!(err.contains("parse_worker"));
    }

    #[test]
    fn test_engine_config_uses_default_fetch_timeout_ms() {
        let conf = EngineConfig::default();
        assert_eq!(conf.fetch_timeout_ms(), default_fetch_timeout_ms());
    }

    #[test]
    fn test_engine_config_init_uses_performance_defaults() {
        let conf = EngineConfig::init("/tmp/wparse-test");
        let defaults = PerformanceConf::default();
        assert_eq!(conf.performance, defaults);
    }

    #[test]
    fn test_engine_config_accepts_fetch_timeout_ms() {
        let conf: EngineConfig = toml::from_str(
            r#"
            [performance]
            fetch_timeout_ms = 1200
            "#,
        )
        .expect("parse config with performance.fetch_timeout_ms");
        assert_eq!(conf.fetch_timeout_ms(), 1200);
    }

    #[test]
    fn test_models_conf_accepts_knowledge_root() {
        let conf: EngineConfig = toml::from_str(
            r#"
            [models]
            knowledge = "${CASE_PATH}/models/knowledge"
            "#,
        )
        .expect("parse config with models.knowledge");
        assert_eq!(conf.knowledge_root(), "${CASE_PATH}/models/knowledge");
    }

    #[test]
    fn test_conf_absolutize_resolves_knowledge_root() {
        let conf: EngineConfig = toml::from_str::<EngineConfig>(
            r#"
            [models]
            knowledge = "./custom/knowledge"
            "#,
        )
        .expect("parse config with relative knowledge root")
        .conf_absolutize("/work");
        assert_eq!(conf.knowledge_root(), "/work/custom/knowledge");
    }

    #[test]
    fn test_project_remote_conf_accepts_fields() {
        let conf: EngineConfig = toml::from_str(
            r#"
            [project_remote]
            enabled = true
            repo = "ssh://git@github.com/acme/wp-project.git"
            init_version = "1.4.2"
            "#,
        )
        .expect("parse config with project_remote");
        assert!(conf.project_remote().enabled);
        assert_eq!(
            conf.project_remote().repo,
            "ssh://git@github.com/acme/wp-project.git"
        );
        assert_eq!(conf.project_remote().init_version, "1.4.2");
    }

    #[test]
    fn test_project_remote_conf_accepts_credentials() {
        let conf: EngineConfig = toml::from_str(
            r#"
            [project_remote]
            enabled = true
            repo = "https://git.example.com/acme/wp-project.git"
            username = "git-user"
            password = "s3cret-token"

            [project_remote.models]
            repo = "https://git.example.com/acme/models.git"
            username = "group-user"
            password = "group-token"
            "#,
        )
        .expect("parse config with project_remote credentials");
        let remote = conf.project_remote();
        assert_eq!(remote.username, "git-user");
        assert_eq!(remote.password, "s3cret-token");
        let models = remote.models.as_ref().expect("models group");
        assert_eq!(models.username, "group-user");
        assert_eq!(models.password, "group-token");
    }

    #[test]
    fn test_project_remote_credentials_are_optional() {
        let conf: EngineConfig = toml::from_str(
            r#"
            [project_remote]
            enabled = true
            repo = "https://git.example.com/acme/wp-project.git"
            "#,
        )
        .expect("parse config without credentials");
        let remote = conf.project_remote();
        assert!(remote.username.is_empty());
        assert!(remote.password.is_empty());

        let body = toml::to_string(&conf).expect("serialize config");
        assert!(!body.contains("username"), "got: {body}");
        assert!(!body.contains("password"), "got: {body}");
    }

    #[test]
    fn test_project_remote_password_accepts_token_alias() {
        let conf: EngineConfig = toml::from_str(
            r#"
            [project_remote]
            enabled = true
            username = "git-user"
            token = "gitea-access-token"
            "#,
        )
        .expect("parse config with token alias");
        assert_eq!(conf.project_remote().password, "gitea-access-token");
    }

    #[test]
    fn test_project_remote_debug_redacts_repo_url_credentials() {
        let conf: EngineConfig = toml::from_str(
            r#"
            [project_remote]
            enabled = true
            repo = "https://embedded-user:embedded-token@git.example.com/acme/repo.git"
            username = "git-user"
            password = "s3cret-token"
            "#,
        )
        .expect("parse config with embedded credentials");
        let debug = format!("{:?}", conf.project_remote());
        assert!(
            !debug.contains("embedded-token"),
            "debug leaked token: {debug}"
        );
        assert!(
            !debug.contains("embedded-user"),
            "debug leaked user: {debug}"
        );
        assert!(
            debug.contains("https://***@git.example.com"),
            "got: {debug}"
        );
        assert!(
            !debug.contains("s3cret-token"),
            "debug leaked password: {debug}"
        );
    }

    #[test]
    fn test_project_remote_group_debug_redacts_repo_url_credentials() {
        let conf: EngineConfig = toml::from_str(
            r#"
            [project_remote]
            enabled = true

            [project_remote.models]
            repo = "https://group-user:group-token@git.example.com/models.git"
            username = "group-user"
            password = "group-token"
            "#,
        )
        .expect("parse config with embedded group credentials");
        let models = conf.project_remote().models.as_ref().expect("models");
        let debug = format!("{models:?}");
        assert!(
            !debug.contains("group-token"),
            "debug leaked token: {debug}"
        );
        assert!(
            !debug.contains("group-user:"),
            "debug leaked userinfo: {debug}"
        );
        assert!(
            debug.contains("https://***@git.example.com"),
            "got: {debug}"
        );
    }

    #[test]
    fn test_project_remote_credentials_expand_sec_dict() {
        let conf: EngineConfig = toml::from_str(
            r#"
            [project_remote]
            enabled = true
            repo = "https://git.example.com/acme/wp-project.git"
            username = "${SEC_WP_GIT_USER}"
            password = "${SEC_WP_GIT_TOKEN}"
            "#,
        )
        .expect("parse config with credential placeholders");
        // `orion-sec` normalizes `wp_git_user` in sec_key.toml to this key.
        let mut dict = EnvDict::new();
        dict.insert("SEC_WP_GIT_USER", orion_variate::ValueType::from("ci-user"));
        dict.insert(
            "SEC_WP_GIT_TOKEN",
            orion_variate::ValueType::from("ci-token"),
        );
        let remote = conf.env_eval(&dict).project_remote().clone();
        assert_eq!(remote.username, "ci-user");
        assert_eq!(remote.password, "ci-token");
    }

    #[test]
    fn test_project_remote_password_is_redacted_from_debug_and_serialization() {
        let conf: EngineConfig = toml::from_str(
            r#"
            [project_remote]
            enabled = true
            repo = "https://git.example.com/acme/wp-project.git"
            username = "git-user"
            password = "s3cret-token"
            "#,
        )
        .expect("parse config with project_remote credentials");
        let debug = format!("{:?}", conf.project_remote());
        assert!(
            !debug.contains("s3cret-token"),
            "debug leaked password: {debug}"
        );
        assert!(
            debug.contains("<redacted>"),
            "debug should mark redaction: {debug}"
        );

        let body = toml::to_string(&conf).expect("serialize config");
        assert!(
            !body.contains("s3cret-token"),
            "serialization leaked password: {body}"
        );
        assert!(
            body.contains("username = \"git-user\""),
            "username should be kept: {body}"
        );
    }

    #[test]
    fn test_project_remote_conf_accepts_enable_key() {
        let conf: EngineConfig = toml::from_str(
            r#"
            [project_remote]
            enable = true
            "#,
        )
        .expect("parse config with project_remote.enable");
        assert!(conf.project_remote().enabled);
    }

    #[test]
    fn test_runtime_state_dir_defaults_to_dot_run() {
        let conf: EngineConfig = toml::from_str("version = \"1.0\"").expect("parse minimal config");
        assert_eq!(conf.runtime_state_dir(), ".run");
        assert_eq!(conf.runtime(), &RuntimeConf::default());
    }

    #[test]
    fn test_runtime_conf_rejects_unknown_fields() {
        let err = toml::from_str::<EngineConfig>("[runtime]\nfoo = 1\n").unwrap_err();
        assert!(
            err.to_string().contains("foo"),
            "unknown runtime keys must be rejected: {err}"
        );
    }

    #[test]
    fn test_runtime_state_dir_is_absolutized_against_work_root() {
        let conf = toml::from_str::<EngineConfig>(
            r#"
            [runtime]
            state_dir = "state"
            "#,
        )
        .expect("parse runtime conf")
        .conf_absolutize("/work");
        assert_eq!(conf.runtime_state_dir(), "/work/state");
    }

    #[test]
    fn test_runtime_state_dir_keeps_absolute_path() {
        let conf = toml::from_str::<EngineConfig>(
            r#"
            [runtime]
            state_dir = "/var/lib/wparse-state"
            "#,
        )
        .expect("parse runtime conf")
        .conf_absolutize("/work");
        assert_eq!(conf.runtime_state_dir(), "/var/lib/wparse-state");
    }

    #[test]
    fn test_runtime_state_dir_expands_env() {
        let conf: EngineConfig = toml::from_str(
            r#"
            [runtime]
            state_dir = "${WPARSE_STATE_DIR}"
            "#,
        )
        .expect("parse runtime conf");
        let mut dict = EnvDict::new();
        dict.insert("WPARSE_STATE_DIR", orion_variate::ValueType::from("/state"));
        let conf = conf.env_eval(&dict).conf_absolutize("/work");
        assert_eq!(conf.runtime_state_dir(), "/state");
    }

    #[test]
    fn test_default_runtime_section_is_not_serialized() {
        let body = toml::to_string(&EngineConfig::default()).expect("serialize default config");
        assert!(!body.contains("[runtime]"), "got: {body}");
        assert!(!body.contains("state_dir"), "got: {body}");

        let conf: EngineConfig = toml::from_str(
            r#"
            [runtime]
            state_dir = "/state"
            "#,
        )
        .expect("parse runtime conf");
        let body = toml::to_string(&conf).expect("serialize runtime config");
        assert!(body.contains("[runtime]"), "got: {body}");
        assert!(body.contains("state_dir = \"/state\""), "got: {body}");
    }

    #[test]
    fn test_runtime_state_dir_resolves_through_state_dir_type() {
        let conf = toml::from_str::<EngineConfig>(
            r#"
            [runtime]
            state_dir = "state"
            "#,
        )
        .expect("parse runtime conf")
        .conf_absolutize("/work");
        let dir = crate::state::StateDir::resolve(Path::new("/work"), conf.runtime_state_dir())
            .expect("resolve state dir");
        assert_eq!(
            dir.file("authority.sqlite"),
            Path::new("/work/state/authority.sqlite")
        );
    }

    #[test]
    fn test_engine_config_serializes_project_remote_as_snake_case() {
        let toml = toml::to_string(&EngineConfig::default()).expect("serialize engine config");
        assert!(
            toml.contains("[project_remote]"),
            "serialized config should use snake_case section name"
        );
        assert!(
            !toml.contains("[project-remote]"),
            "serialized config should not use kebab-case section name"
        );
    }

    #[test]
    fn test_engine_config_omits_default_admin_api() {
        let toml = toml::to_string(&EngineConfig::default()).expect("serialize engine config");
        assert!(
            !toml.contains("[admin_api]"),
            "default admin API config must stay out of generated wparse.toml"
        );
    }

    #[test]
    fn test_engine_config_serializes_custom_admin_api() {
        let mut conf = EngineConfig::default();
        conf.admin_api.enabled = true;
        let toml = toml::to_string(&conf).expect("serialize engine config");
        assert!(toml.contains("[admin_api]"));
        assert!(toml.contains("enabled = true"));
    }

    #[test]
    fn test_admin_api_auth_omits_mode_field() {
        let mut conf = EngineConfig::default();
        conf.admin_api.enabled = true;

        let toml = toml::to_string(&conf).expect("serialize engine config");
        assert!(toml.contains("[admin_api.auth]"), "{toml}");
        assert!(
            !toml.contains("mode = "),
            "auth mode is implicit (bearer token) and must not be serialized: {toml}"
        );
    }

    #[test]
    fn test_admin_api_auth_rejects_removed_mode_field() {
        let err = toml::from_str::<EngineConfig>(
            r#"
            [admin_api.auth]
            mode = "bearer_token"
            token_file = "runtime/admin_api.token"
            "#,
        )
        .expect_err("admin_api.auth.mode should no longer be accepted")
        .to_string();
        assert!(err.contains("unknown field"), "{err}");
        assert!(err.contains("mode"), "{err}");
    }

    #[test]
    fn test_admin_api_token_file_env_eval_uses_home() {
        let _guard = home_lock().lock().expect("lock HOME override");
        let temp = tempfile::tempdir().expect("create temp home");
        let _home = HomeOverride::new(temp.path());

        let conf = EngineConfig::default()
            .env_eval(&orion_variate::EnvDict::new())
            .conf_absolutize("/work");

        assert_eq!(
            conf.admin_api().auth.token_file,
            temp.path()
                .join(".warp_parse")
                .join("admin_api.token")
                .display()
                .to_string()
        );
    }

    #[test]
    fn validate_section_defaults_and_roundtrips() {
        let conf: EngineConfig = toml::from_str("version = \"1.0\"\n").expect("parse");
        assert_eq!(conf.validate_conf().deny_duplicate_oml, None);
        assert!(!conf.deny_duplicate_oml());

        let conf: EngineConfig =
            toml::from_str("version = \"1.0\"\n[validate]\ndeny_duplicate_oml = true\n")
                .expect("parse [validate]");
        assert_eq!(conf.validate_conf().deny_duplicate_oml, Some(true));
        assert!(conf.deny_duplicate_oml());

        let out = toml::to_string(&conf).expect("serialize");
        assert!(out.contains("[validate]"), "{out}");

        let default_out = toml::to_string(&EngineConfig::default()).expect("serialize default");
        assert!(!default_out.contains("[validate]"), "{default_out}");

        let mut overridden = EngineConfig::default();
        overridden.set_deny_duplicate_oml(true);
        assert!(overridden.deny_duplicate_oml());
    }

    #[test]
    fn validate_section_rejects_unknown_fields() {
        let err = toml::from_str::<EngineConfig>(
            "version = \"1.0\"\n[validate]\ndeny_duplicate_oml = true\ntypo = 1\n",
        )
        .expect_err("unknown [validate] field must fail")
        .to_string();
        assert!(err.contains("typo"), "{err}");
    }

    #[test]
    fn test_conf_absolutize_resolves_admin_api_relative_paths() {
        let conf = EngineConfig {
            admin_api: AdminApiConf {
                enabled: true,
                bind: default_admin_api_bind(),
                request_timeout_ms: default_admin_api_request_timeout_ms(),
                max_body_bytes: default_admin_api_max_body_bytes(),
                tls: AdminApiTlsConf {
                    enabled: true,
                    cert_file: "./tls/server.crt".to_string(),
                    key_file: "./tls/server.key".to_string(),
                },
                auth: AdminApiAuthConf {
                    token_file: "runtime/admin_api.token".to_string(),
                },
            },
            ..EngineConfig::default()
        }
        .conf_absolutize("/work");

        assert_eq!(conf.admin_api().tls.cert_file, "/work/tls/server.crt");
        assert_eq!(conf.admin_api().tls.key_file, "/work/tls/server.key");
        assert_eq!(
            conf.admin_api().auth.token_file,
            "/work/runtime/admin_api.token"
        );
    }
}
