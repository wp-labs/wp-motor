# wparse 自监控指标

monitor 按窗口把进程累计统计改成指标记录，再发送到该组下的全部出口。业务 OML 和终端统计表保持原有格式。

```json
{"__name__":"wparse_receive_data","values":300,"ts":1798020001234,"instance":"12345","source_type":"syslog","wp_access_ip":"gateway-a","source_name":"gateway-a"}
```

- `instance` 为当前 PID 的十进制字符串。
- `values` 是进程启动以来的累计值。同一序列连续两窗若分别新增 300、200，会依次输出 300、500。进程重启后从 0 重新累计。
- pick_stat、parse_stat 分别输出 `wparse_receive_data`、`wparse_parse_all` 的累计 total。sink_stat 输出 `wparse_send_to_sink` 的累计 success。sink_dropped_total 输出 `wparse_sink_dropped_total` 的累计值。运行时通道计数输出 `wparse_runtime_total`。隐私指标沿用原名及累计 total。
- 知识库统计沿用原指标名并输出累计 total：`kdb_reload`（provider、outcome）、`kdb_cache`（layer、provider、outcome）、`kdb_query`（provider、mode、status）和 `kdb_query_latency_bucket`（provider、mode、status、latency_bucket）。
- 其他非空的自定义统计 key 也会沿用配置名作为 `__name__`，并输出累计 total。自定义 key 需要符合目标 sink 对指标名的要求。
- 采集维度直接使用 `source_type`、`package_name`、`rule_name`、`sink_group`、`sink_name`。`wp_access_ip` 保留原名，同时新增 `source_name`：有 `wp_access_ip` 时取其值，缺少时用具体 target。
- 某条序列以前出现过、本窗没有新增量时，继续输出上次累计值和完整标签，只更新 `ts`。启动后从未出现过的序列不补点。不再为 pick 空闲窗口补只有 source key 的零值行。
- `ts` 为同一采样批次共用的 Unix 毫秒整数。停机时先把尾窗并入累计，再尝试发送累计快照。
- 统计计数按 `u64` 累加。写出 `values` 时若超过 `i64::MAX` 则回绕到 0，因此 `values` 保持非负。
- 统计 key 为空时静默跳过，不写入 monitor 出口；非空自定义 key 会沿用配置名写入。
- sink group 入口统计（target 以 `@recv` 结尾，例如 `demo@recv`）只保留在终端统计表，不写入 monitor 指标。
- 终端 `--print_stat` 仍输出窗口表和累计表，打印时机不变。

VictoriaMetrics sink 默认按 gauge 接收当前值。未写 `[[metrics]]`，或声明了但省略 `type`，都会用最新 `values` 覆盖。只有显式 `type = "counter"` 时，sink 才会把每条输入当增量再累加。累计 `values` 若仍按 counter 写入，VM 中的值会被重复累加。
