# wparse 自监控指标

monitor 按窗口把统计增量改成指标记录，再发送到该组下的全部出口。业务 OML 和终端统计表保持原有格式。

```json
{"__name__":"wparse_receive_data","values":300,"ts":1798020001234,"instance":"12345","source_type":"syslog","wp_access_ip":"gateway-a","source_name":"gateway-a"}
```

- `instance` 为当前 PID 的十进制字符串。
- `values` 是窗口增量。pick_stat、parse_stat 分别输出 `wparse_receive_data`、`wparse_parse_all` 的 total。sink_stat 输出 `wparse_send_to_sink` 的 success。sink_dropped_total 输出 `wparse_sink_dropped_total`。运行时通道计数输出 `wparse_runtime_total`。隐私指标沿用原名及 total。
- 知识库统计沿用原指标名并输出 total：`kdb_reload`（provider、outcome）、`kdb_cache`（layer、provider、outcome）、`kdb_query`（provider、mode、status）和 `kdb_query_latency_bucket`（provider、mode、status、latency_bucket）。
- 其他非空的自定义统计 key 也会沿用配置名作为 `__name__`，并输出 total。自定义 key 需要符合目标 sink 对指标名的要求。
- 采集维度直接使用 `source_type`、`package_name`、`rule_name`、`sink_group`、`sink_name`。`wp_access_ip` 保留原名，同时新增 `source_name`：有 `wp_access_ip` 时取其值，缺少时用具体 target。
- `ts` 为同一采样批次共用的 Unix 毫秒整数。停机时尝试发送待处理尾窗。
- 统计 key 为空时静默跳过，不写入 monitor 出口；非空自定义 key 会沿用配置名写入。
- sink group 入口统计（target 以 `@recv` 结尾，例如 `demo@recv`）只保留在终端统计表，不写入 monitor 指标。
- pick 空闲窗口不再补只有 source key 的零值行；没有新接收数据时该窗口不输出 `wparse_receive_data`。
