use crate::sinks::backends::blackhole::BlackHoleSink;
use crate::sinks::backends::blackhole_factory::BlackHoleFactory;
use crate::sinks::backends::file_factory::FileFactory;
use crate::sinks::backends::syslog::SyslogFactory;
use crate::sinks::backends::tcp::TcpFactory;
use crate::sinks::backends::test_rescue::TestRescueFactory;
use crate::sinks::backends::udp::UdpFactory;

pub fn register_builtin_factories() {
    wp_core_connectors::registry::register_sink_factory(BlackHoleFactory);
    wp_core_connectors::registry::register_sink_factory(FileFactory);
    wp_core_connectors::registry::register_sink_factory(SyslogFactory);
    wp_core_connectors::registry::register_sink_factory(TcpFactory);
    wp_core_connectors::registry::register_sink_factory(UdpFactory);
    wp_core_connectors::registry::register_sink_factory(TestRescueFactory);

    wp_log::info_ctrl!("sink factories registered: BlackHole, File, Syslog, Tcp, Udp, TestRescue");
}

#[allow(dead_code)]
pub fn make_blackhole_sink() -> Box<dyn wp_connector_api::AsyncSink> {
    Box::new(BlackHoleSink::new(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compat::LegacyOwe;
    use orion_error::UnifiedReason;
    use wp_connector_api::{
        AsyncRawDataSink, AsyncRecordSink, SinkFactory, SinkReason, SinkResult,
    };
    use wp_model_core::model::DataRecord;

    #[tokio::test(flavor = "multi_thread")]
    async fn file_factory_supports_fmt_param() -> SinkResult<()> {
        let tmp = std::env::temp_dir().join(format!("wp_file_factory_fmt_{}.log", nano_ts()));
        let mut params = toml::value::Table::new();
        params.insert(
            "base".into(),
            toml::Value::String(tmp.parent().unwrap().to_string_lossy().into()),
        );
        params.insert(
            "file".into(),
            toml::Value::String(tmp.file_name().unwrap().to_string_lossy().into()),
        );
        params.insert("fmt".into(), toml::Value::String("json".into()));
        let spec = wp_connector_api::SinkSpec {
            group: String::new(),
            name: "t".into(),
            kind: "file".into(),
            connector_id: String::new(),
            params: wp_connector_api::parammap_from_toml_table(params),
            filter: None,
        };
        let ctx = wp_connector_api::SinkBuildCtx::new(std::env::current_dir().unwrap());
        let init = FileFactory.build(&spec, &ctx).await?;
        let mut sink = init.sink;
        let rec = DataRecord::default();
        AsyncRecordSink::sink_record(sink.as_mut(), &rec).await?;
        AsyncRawDataSink::sink_str(sink.as_mut(), "\n").await?;
        AsyncRawDataSink::sink_str(sink.as_mut(), "").await?;
        drop(sink);
        let body =
            std::fs::read_to_string(tmp).owe(SinkReason::Uvs(UnifiedReason::system_error()))?;
        assert!(body.trim_start().starts_with("{"));
        Ok(())
    }

    /// 内建注册表必须能按 kind 查回 udp，并暴露 `udp_sink` 定义
    /// （新工程模板生成、`connectors` 列表都依赖它）。
    #[test]
    fn register_builtin_factories_registers_udp() {
        register_builtin_factories();

        assert!(
            wp_core_connectors::registry::get_sink_factory("udp").is_some(),
            "udp sink factory must be registered"
        );
        assert!(
            wp_core_connectors::registry::list_sink_kinds()
                .iter()
                .any(|k| k == "udp"),
            "udp must be listed among sink kinds"
        );
        let def = wp_core_connectors::registry::registered_sink_defs()
            .into_iter()
            .find(|d| d.id == "udp_sink")
            .expect("udp_sink def from registered factories");
        assert_eq!(def.kind, "udp");
    }

    /// udp 作为内建 sink 必须能从引擎侧直接用起来：builtin def 可见、factory 能建、报文能发出。
    #[tokio::test(flavor = "multi_thread")]
    async fn udp_factory_is_builtin_and_sends_datagrams() {
        assert!(
            wp_core_connectors::builtin::sink_def("udp_sink").is_some(),
            "udp_sink builtin def must be visible to the engine"
        );

        let recv = tokio::net::UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("bind udp receiver");
        let port = recv.local_addr().unwrap().port();
        let mut params = toml::value::Table::new();
        params.insert("addr".into(), toml::Value::String("127.0.0.1".into()));
        params.insert("port".into(), toml::Value::Integer(port as i64));
        let spec = wp_connector_api::SinkSpec {
            group: String::new(),
            name: "u".into(),
            kind: "udp".into(),
            connector_id: "udp_sink".into(),
            params: wp_connector_api::parammap_from_toml_table(params),
            filter: None,
        };
        let ctx = wp_connector_api::SinkBuildCtx::new(std::env::current_dir().unwrap());
        let mut init = UdpFactory.build(&spec, &ctx).await.expect("build udp sink");
        AsyncRawDataSink::sink_str(init.sink.as_mut(), "udp-hello")
            .await
            .expect("sink str");

        let mut buf = [0u8; 64];
        let n = tokio::time::timeout(std::time::Duration::from_secs(2), recv.recv(&mut buf))
            .await
            .expect("recv timed out")
            .expect("recv failed");
        assert_eq!(&buf[..n], b"udp-hello");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn null_factory_is_noop() -> SinkResult<()> {
        let spec = wp_connector_api::SinkSpec {
            group: String::new(),
            name: "n".into(),
            kind: "null".into(),
            connector_id: String::new(),
            params: wp_connector_api::parammap_from_toml_table(toml::value::Table::new()),
            filter: None,
        };
        let ctx = wp_connector_api::SinkBuildCtx::new(std::env::current_dir().unwrap());
        let init = BlackHoleFactory.build(&spec, &ctx).await?;
        let mut sink = init.sink;
        AsyncRawDataSink::sink_str(sink.as_mut(), "hello").await?;
        Ok(())
    }

    fn nano_ts() -> i128 {
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0).into()
    }
}
