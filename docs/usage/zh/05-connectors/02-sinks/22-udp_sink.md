# UDP Sink

UDP sink 把每条消息作为**独立 UDP 数据报**发往目标地址；没有分帧、TLS 和重连（UDP 本身无连接语义）。

## 连接器定义

```toml
[[connectors]]
id = "udp_sink"
type = "udp"
allow_override = ["addr", "port", "fmt", "send_buffer_size", "protocol"]

[connectors.params]
addr = "127.0.0.1"
port = 514
fmt = "raw"
send_buffer_size = 65536
```

## 可用参数

- `addr`：目标地址，支持 IPv4 / IPv6 字面量与域名（**必填**）。
- `port`：目标端口（1–65535），默认 `514`。
- `fmt`：文本输出格式，默认 `raw`；可选 `json`、`csv`、`show`、`kv`、`proto`、`proto-text`。
- `send_buffer_size`：内核发送缓冲区大小（字节），默认 `65536`，合法范围 `1`–`67108864`；平台拒绝该值时只告警，不影响发送。

非法的 `port` / `fmt` / `send_buffer_size` 会在配置校验阶段报错（`wpadm check`），不会拖到运行期。

## 配置示例

```toml
version = "2.0"
[sink_group]
name = "/sink/udp_basic"
oml  = ["application_logs"]

[[sink_group.sinks]]
name = "udp_output"
connect = "udp_sink"
params = { addr = "127.0.0.1", port = 5514, fmt = "json" }
```

## 行为说明

- **一条消息一个 datagram**：`sink_str` / `sink_record` 每次调用发一个数据报，批量接口逐条发送，不合并、不追加分隔符。
- **`wp_oml_name`**：与 `tcp` / `syslog` / `file` sink 一致，带 `oml_name` 的批次会把窗口名作为 `wp_oml_name` 字段追加到记录（`fmt = raw` 时表现为末尾多一个值，`fmt = json` 时为独立字段）。
- **发送错误按瞬时错误处理**：UDP 无连接，不重建 socket；典型场景是对端未监听时内核返回一次 `Connection refused`，下一次发送即可成功。持续失败时按既有 rescue 流程处理。
- **单报文大小受平台限制**：超过上限时该条发送失败（`Message too long`），失败记录走 rescue 流程。Linux 上限约 65507 字节，macOS 默认 `net.inet.udp.maxdgram` 为 9216 字节。
- **不支持限速**：`rate_limit` 对 UDP sink 不生效（与 `syslog` 的 UDP 模式一致）。
- **目标地址在构建期解析**：域名只在建 sink 时解析一次，DNS 变更需重启；双栈域名按解析结果顺序取第一个地址。
