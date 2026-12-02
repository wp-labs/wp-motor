# UDP Sink

The UDP sink sends every message as a **separate UDP datagram** to the target address. There is no framing, no TLS and no reconnect (UDP has no connection semantics).

## Connector Definition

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

## Available Parameters

- `addr`: target address, IPv4 / IPv6 literal or hostname (**required**).
- `port`: target port (1–65535), default `514`.
- `fmt`: text output format, default `raw`; one of `json`, `csv`, `show`, `kv`, `proto`, `proto-text`.
- `send_buffer_size`: kernel send buffer in bytes, default `65536`, valid range `1`–`67108864`. If the platform rejects the value the sink only logs a warning instead of failing.

Invalid `port` / `fmt` / `send_buffer_size` are rejected during config validation (`wpadm check`), not at runtime.

## Configuration Example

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

## Behaviour

- **One datagram per message**: each `sink_str` / `sink_record` call sends one datagram; batch APIs send records one by one without merging or separators.
- **`wp_oml_name`**: like the `tcp` / `syslog` / `file` sinks, batches carrying `oml_name` get the window name appended as a `wp_oml_name` field (a trailing value with `fmt = raw`, a separate field with `fmt = json`).
- **Send errors are treated as transient**: UDP has no connection, so the socket is never rebuilt. A typical case is one `Connection refused` when nothing listens on the target; the next send succeeds.
- **Datagram size is bounded by the platform**: oversized messages fail with `Message too long` and follow the normal rescue path. Linux allows about 65507 bytes, macOS defaults to `net.inet.udp.maxdgram` = 9216 bytes.
- **No rate limiting**: `rate_limit` does not apply to the UDP sink (same as the `syslog` sink in UDP mode).
- **Target resolved at build time**: hostnames are resolved once when the sink is built, so DNS changes require a restart; dual-stack names use the first resolved address.

## Validating with wpgen

```toml
# conf/wpgen.toml
[generator]
mode = "sample"
count = 10000

[output]
connect = "udp_sink"

[output.params]
addr = "127.0.0.1"
port = 5514
fmt = "json"
```

Use `nc -ul 5514` (or any UDP listener) on the target host to confirm datagrams arrive.
