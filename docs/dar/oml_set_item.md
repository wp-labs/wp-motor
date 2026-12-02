# OML 多转换设计：1 rule : 1 oml set : n oml item

- 状态：P0–P2 已实现（解析层 + 加载索引 + 运行期 fan-out），P3 待实施
- 关联 issue：wp-labs/warp-parse#380
- 涉及 crate：`wp-oml`、`wp-proj`、`wp-motor`（engine）、`tree-sitter-oml`
- 关键词：OML、多模型、set/item、fan-out、订阅

## 实现进度

| 阶段 | 状态 | 说明 |
|---|---|---|
| P0 | ✅ 已完成 | `[[key]]`、`OmlSet`/`OmlItem`、set 级 `static`、`---` 整行化、`rule`/`name` 字符集修复；`wp-oml` 397 个 lib 测试通过 |
| P1 | ✅ 已完成 | `OmlSet::load`、set/item 索引、`sink_mdl_relation` item 级、`alloc_sink_res` 按 set 聚合、`wproj check` 整文件校验；set 内不同 item 可分属不同 group |
| P2 | ✅ 已完成 | `get_match_set`（仍单 set）+ item fan-out、per-item 失败隔离、`wp_oml_name` 限定名 |
| P3 | ✅ 核心完成 | tree-sitter-oml 文法/formatter/queries/docs/示例已完成；`wp-station` / `wp-editor` 按项目决定不在本次范围 |

P0 涉及文件：`crates/wp-oml/src/language/types/model.rs`、`crates/wp-oml/src/parser/oml_conf.rs`、`crates/wp-oml/src/parser/keyword.rs`、`crates/wp-oml/src/core/model/object.rs`。

P1/P2 验证：`wp-engine` 457、`wp-oml` 413、`wp-proj` 136 个 lib 测试通过；`wp-engine` 全部集成测试通过。

P3 说明：

- `tree-sitter-oml`：新增 `item` / `item_key` / `rule_list` 节点，`separator` 支持 `>=3` 个 `-`；formatter 支持 `[[key]]` 行；`cargo test` 通过，`tree-sitter parse examples/multi_item.oml` 无 ERROR。
- `wp-station` / `wp-editor`：按项目决定不在本次范围；`wp-station` 的源码改动保留但未编译验证，`wp-editor` 未改动。
- `editor/wasm/tree-sitter-oml.wasm` 需要可用的 tree-sitter wasm 工具链（或先 `npm install`）重建；本次未重建。

---

## 1. 背景与问题

当前 OML 的模型粒度是「一个 `.oml` 文件 = 一个模型」，并且一条 WPL rule 在执行期只能命中一个 OML 模型。实际需要：**一个订阅（一条 WPL rule）同时产出多个 OML 转换结果**。

「一条 rule 只能 OML 订阅一次」不是文档约定，而是结构性强约束：

| 闸门 | 数据结构 | 语义 | 位置 |
|------|---------|------|------|
| rule → sink group | `rule_sink_idx: HashMap<RuleKey, Vec<RuleSinkBinding>>` | 一条 rule 可绑定多个组（按 item 分发） | `src/resources/indexing/rule_index.rs` |
| rule → model | `rule_mdl_relation: HashMap<RuleKey, (ModelName, String)>` | 一条 rule 只存一个模型 | `src/resources/core/manager/res_manager.rs` |
| model → sink group | `mdl_sink_map: HashMap<ModelName, (SinkID, String)>` | 一个模型只属于一个组 | `src/resources/core/manager/indexing.rs` |
| 执行期选模型 | `get_match_oml` 首次命中即返回 | 只跑一个模型 | `src/sinks/routing/dispatcher/oml.rs` |

补充事实：

- sink group 的模型容器本来就是 `Vec`：`SinkResUnit { aggregate_mdl: Vec<DataModel> }`；`alloc_sink_res` 会把多个模型都装进去，但执行时被 `get_match_oml` 截断成单值。
- 下游已支持多模型输出：`ProcMeta::OmlName` + `BatchMeta.oml_name` 按段切批，已有 `mixed_oml_package_splits_batches_by_oml_name` 测试（`src/sinks/runtime/manager.rs`）。
- 违反约束时是**静默取胜**：`rule_sink_db.update` 最长 matcher 胜、等长保先；`update_sink_mdl_index` 最短跳过、等长改成后写入；两者 tie 方向相反，因此有 `find_binding_conflicts` 专门报「规则索引与模型索引在 tie 时分叉」。

结论：多转换必须做在**唯一的那个订阅内部**，不能靠「再订阅一次」。

---

## 2. 设计不变量

| 编号 | 不变量 | 保障方式 |
|---|---|---|
| I1 | 一条 WPL rule 只被**一个 set** 订阅 | `rule_sink_db` 仍单值；set 间最长匹配、等长报错 |
| I2 | 一个 set 可含 N 个 item，各自产出输出 | `set → items` 1:N |
| I3 | 一条 rule 的数据可按 item 分发到**多个 group** | rule → group 允许 1:N，但每个 item 只能属于一个 group |
| I4 | 旧 `.oml` 文件行为完全不变 | 无 `[[` → 隐式单 item，限定名 = set 名 |
| I5 | 输出可区分、可统计 | `wp_oml_name` = 限定名，可选 `wp_oml_set` |

---

## 3. 总体架构

```mermaid
flowchart TD
    A[WPL rule 解析] --> B[rule_sink_db: 该 rule 的所有 owner group]
    B --> C[各 group 的 ResolvedSet 列表]
    C --> D{set.rules 匹配 rule?}
    D -->|命中唯一 set| E[按该 group 的 ItemSelection 投影]
    E --> F[item 1 transform]
    E --> G[item 2 transform]
    E --> H[item N transform]
    F --> I[输出 meta = set.item1]
    G --> J[输出 meta = set.item2]
    H --> K[输出 meta = set.itemN]
    I --> L[各组内 sink 按 cond 分发]
    J --> L
    K --> L
```

关键：**set 选择仍是单值**（I1），**item 执行是 1:N**（I2），**一条 rule 可按 item 投递到多个 group**（I3，每个 item 只属于一个 group）。

---

## 4. 类型模型

### 4.1 wp-oml 层

```rust
pub struct SetName(String);      // [A-Za-z0-9_/-]+，禁 '.'
pub struct ItemKey(String);      // [A-Za-z0-9_-/]+，禁 '.'

#[derive(Clone)]
pub struct OmlItem {
    key: ItemKey,
    model: ObjModel,             // model.name() = 限定名 "set.key"
}

#[derive(Clone)]
pub struct OmlSet {
    name: SetName,
    rules: WildArray,
    enable: bool,
    items: Vec<OmlItem>,
    /// set 级 static 只求值一次，item 共享（Arc 克隆）
    static_fields: HashMap<String, Arc<DataField>>,
}
```

设计要点：

- **复用 `ObjModel` 作为 item 载体**：`items`、`has_temp_fields`、`static_fields` 都沿用。
- `ObjModel.name()` 对 item 返回**限定名**（`web_outputs.x`），因此 `ProcMeta::OmlName` / `wp_oml_name` 不需要改类型；旧文件（隐式 item）返回 set 名，输出不变。
- `DataModel` 保留给现有单模型视图/基准；运行期改用 `OmlSet`，不强行合并以降低改造面。

### 4.2 engine 资源层

```rust
pub struct ResManager {
    // 单一事实来源
    set_res: HashMap<SetName, Arc<OmlSet>>,
    // matcher 解析用
    item_index: HashMap<ItemId, (Arc<OmlSet>, usize)>,
    // 展示/校验用，保持“最佳匹配”语义
    rule_set_relation: HashMap<RuleKey, (SetName, String)>,
    // 运行期用：group -> 已解析的 set + 选中 item
    sink_set_relation: HashMap<SinkID, Vec<ResolvedSet>>,
}

pub struct ResolvedSet {
    set: Arc<OmlSet>,
    selection: ItemSelection,   // All | Indices(Vec<usize>)
}
```

`SinkResUnit` 从 `Vec<DataModel>` 改为 `Vec<ResolvedSet>`。

---

## 5. 语法与解析设计

### 5.1 文法

```bnf
file     := set_head "---" set_body
set_head := "name" ":" set_name { "rule" ":" rule_path+ | "enable" ":" bool }
set_body := { static_block } ( item+ | aggregate_item+ )

item         := "[[" item_key "]]" aggregate_item+
item_key     := [A-Za-z0-9_-/]+
set_name     := [A-Za-z0-9_/-]+
rule_path    := [A-Za-z0-9_/*.-]+
```

### 5.2 示例

```oml
name   : web_outputs
rule   : abc-1 /nginx/*
enable : true
---

// set 级静态块，所有 item 共享
static {
    HOST = chars("web-01");
}

[[x]]
uri    : chars = read(request_uri) ;
status : digit = read(status) ;

[[y]]
user   : chars = read(remote_user) ;
```

限定名：

- set：`web_outputs`
- item：`web_outputs.x`、`web_outputs.y`

### 5.3 解析流程

```rust
pub async fn oml_parse_set(data: &mut &str) -> OMLCodeResult<OmlSet> {
    let _guard = StaticSymbolGuard::new();
    let name = oml_conf_head(data)?;
    let _scope = ModelScope::enter(&name);

    let (enable, rules) = parse_set_opts(data)?;   // 复用现有 enable/rule 循环
    kw_head_sep_line(data)?;                        // 整行 '---'

    let set_static = parse_static_blocks(data)?;    // set 级 static

    let mut items = Vec::new();
    multispace0(data)?;
    if peek_str("[[", data).is_ok() {
        while peek_str("[[", data).is_ok() {
            let key = kw_item_head(data)?;          // [[key]]，消费到行尾
            if items.iter().any(|i| i.key == key) {
                return Err(duplicate_item_key(&name, &key));
            }
            let model = parse_item_body(data, &name, &key, &rules, enable)?;
            items.push(OmlItem { key, model });
        }
    } else {
        // 旧格式：隐式单 item，限定名 = set 名
        let model = parse_item_body(data, &name, &name, &rules, enable)?;
        items.push(OmlItem { key: name.into(), model });
    }
    if items.is_empty() {
        return Err(/* set 没有 item */);
    }
    Ok(OmlSet { name, rules, enable, items, static_fields: ... })
}
```

`parse_item_body` 的关键是**先判 `[[` 再解析 aggregate**：

```rust
loop {
    multispace0(data)?;
    if data.is_empty() || peek_str("[[", data).is_ok() { break; }
    model.items.push(oml_aggregate(data)?);
}
```

否则 `take_wild_key`（允许 `[`/`]`）会把 `[[y]]` 当 target 吞掉，报误导性的“缺 `=`”。

### 5.4 item 头解析

```rust
pub fn kw_item_head(data: &mut &str) -> WResult<ItemKey> {
    let _ = multispace0.parse_next(data)?;
    literal("[[")...;
    let key = take_while(1.., ('0'..='9','A'..='Z','a'..='z', ['_','-','/']))...;
    literal("]]")...;
    till_line_ending(data)?;   // 必须独占一行
    Ok(ItemKey(key.to_string()))
}
```

### 5.5 set 级 static 的求值与共享

现有 `finalize_static_blocks` 是 per-model 的。拆成两步：

```rust
// 1) 只求值一次
let materialized = materialize_static(set_static).await?;

// 2) 每个 item 做一次引用重写
for item in &mut items {
    rewrite_static_refs(&mut item.model, &materialized)?;
    item.model.static_fields = materialized.fields.clone(); // Arc，便宜
    compute_sync_flags(&mut item.model);
}
```

避免 N 个 item 重复执行 `lookup` / `sql` 等静态表达式。

### 5.6 顺带修复的语法债

| 问题 | 修复 |
|---|---|
| `rule : abc-1` 解析失败 | `oml_rule_path` 字符集补 `-`、`.`（WPL `take_exact_path` 允许） |
| `name : nginx-1` 解析失败 | 本地 `take_set_name`（`alnum + _ / -`） |
| `----` 报尾随内容 | `kw_head_sep_line` 改为 `>=3` 个 `-` + 消费到行尾 |
| `#` 注释不生效 | `CommentParser` / `mask_comments` 支持 string-aware 的 `#`（行首+行内） |
| 错误定位差 | 解析错误 tag 带 `set` / `set.item` + 行号片段 |

---

## 6. 加载与索引设计

### 6.1 启动顺序

```
1. load WPL index            (现有)
2. load OML sets             → set_res / item_index / rule_set_relation
3. load sink routes          → 每个 group:
     resolve_oml_matchers()  → Vec<ResolvedSet>
     派生 rule_sink_db        （canonical set 级 key）
     sink_set_relation
4. validate                  （重复/未命中/分叉/未选中）
```

### 6.2 matcher 解析

```text
resolve(matcher, set_res) -> Vec<ItemId>
  1. exact set name      → 该 set 全部 item
  2. exact "set.key"     → 单 item
  3. glob over set names → 命中 set 的全部 item
  4. glob over "set.key" → 命中 item
  5. 结果取并集去重
```

| `sink_group.oml` matcher | 选中 |
|---|---|
| `web_outputs` | 该 set 的全部 item |
| `web_outputs.x` | 仅 item `x` |
| `web_outputs.*` | 该 set 全部 item |
| `*` | 全部 set / item |
| `web_*` | 命中的 set 的全部 item |

未命中任何对象 → `UnmatchedBinding`（Error）。

### 6.3 冲突判定归一化

现有 `find_duplicate_matchers` 只比字符串，`"web_outputs"` 与 `"web_outputs.x"` 不会判重。改为：

```text
对每个 concrete rule_key：
  group_g 选中的 item 集合 S_g
  若 |{g | rule_key ∈ rules(set(item)) 且 item ∈ S_g}| > 1 → 冲突
```

- `rule_sink_db` 记录 **set 级 canonical key**（set 名），保证 tie 行为一致。
- `LoadedSinkGroup` 增加 `resolved_items: Vec<ItemId>`，`find_binding_conflicts` 不再依赖 matcher 字符串相等。

---

## 7. 运行期设计

### 7.1 set 选择（保持单值）

```rust
fn get_match_set(&self, rule: &ProcMeta) -> Option<&ResolvedSet> {
    let ProcMeta::WplName(r) = rule else { return None };
    self.res.sets()
        .filter(|rs| rs.set.rules_match(r))
        .max_by_key(|rs| rs.set.best_match_len(r))   // 最长匹配，与现状一致
}
```

### 7.2 fan-out

```text
records = batch 展开
for item_idx in resolved.selection:
    outs = item.model.transform_batch_ref_async(&records, cache)
    for (ctx, out) in zip(contexts, outs):
        if out.is_empty():
            failures.push(annotate(out, item=qualified, ...))
        else:
            successes.push(Transformed { meta: OmlName(qualified), record: out })
```

- **顺序**：item 声明顺序 × 输入顺序，稳定可测。
- **独立性**：`DataRecordRef` 只是 `Vec<&Field>` 视图，`take` 不修改源记录，多 item 读同一输入互不影响。
- **失败隔离**：per-item；A 失败不影响 B。错误记录带 `__oml_item`。
- **meta**：`ProcMeta::OmlName(qualified)`；下游按 `oml_name` 切批的现有逻辑无需改。

### 7.3 统计与性能

- ingress 统计仍按**输入条数**，egress 按 **item 输出条数**，避免吞吐翻 N 倍误判。
- N 个 item = N 次 batch transform；P2 先串行（共享 `&mut cache`），后续可按 item 独立 cache 做并行。
- `static_fields` 用 `Arc<DataField>` 共享，N 个 item 不重复持有大对象。

---

## 8. 校验设计

| 校验 | 级别 | 位置 |
|---|---|---|
| set 名全局唯一 | Error | `wproj check` / loader |
| set 名 / item key 含 `.` | Error | 两者 |
| set 内 item key 唯一 | Error | 解析 |
| item 无 body | Error | 解析 |
| rule 被多个 set 命中（等长 tie） | Error | loader |
| 同一个 item 被多个 group 选中 | Error | conflicts |
| `oml` 指向不存在 set/item | Error | conflicts |
| set 内 item 从未被任何 group 选中 | Warning | conflicts |
| set 无 `rule` | Warning | `wproj check` |

---

## 9. 兼容性设计

| 场景 | 旧行为 | 新行为 |
|---|---|---|
| 旧单模型文件 | 1 模型 | 隐式单 item，**输出/绑定不变** |
| `oml = ["nginx"]` | 匹配模型名 | 匹配 set 名，等价 |
| `oml = ["*"]` + 多模型命中同一 rule | 首个模型生效 | 仍只选一个 set，**不变** |
| `wp_oml_name` | 模型名 | 旧文件仍是 set 名，**不变** |
| 新增 `[[x]]` | 解析失败 | 多 item fan-out（显式 opt-in） |

**不需要全局开关**：多输出只由「作者写 `[[...]]`」触发；存量配置零行为变化。

---

## 10. 观测性

- 输出元字段：`wp_oml_name` = 限定名；可选 `wp_oml_set`。
- 错误记录：`__oml_item`、`__oml_set`、`__src_field_count`、`__out_field_count`。
- 启动日志：每个 group 打印 `set → selected items` 摘要。
- `wproj check` 报告新增 `UnselectedItem`、`ItemBindingConflict`。

---

## 11. 测试设计

| 层 | 用例 |
|---|---|
| parser | 2 item、旧格式、空 item、重复 key、`static` 共享、`abc-1`、`----`、`[[x]] # note`、同行 body 报错 |
| loader | set 注册、item_index、rule_set_relation、legacy 映射 |
| matcher | set / set.item / glob / `*` / 未命中 / 跨 group 重叠 |
| runtime | 1 输入 → N 输出、per-item 失败隔离、meta 正确、顺序稳定 |
| integration | 旧项目回归（单 item 输出逐字节一致） |
| perf | N item 的吞吐与内存基线 |

---

## 12. 分阶段实施

| 阶段 | 内容 | 目录 | 验收 |
|---|---|---|---|
| P0 | `[[ ]]` + `OmlSet` 解析 + static 拆分 + `---`/字符集修复 + 单测 | `crates/wp-oml` | 旧测试全绿，新解析用例通过 |
| P1 | `OmlSet::load`、loader 索引、`wproj check` | `src/resources`、`crates/wp-proj` | 新旧文件均可加载/校验 |
| P2 | `get_match_set` + fan-out + 冲突归一化 + 统计 | `src/sinks`、`src/resources` | 1→N 输出、旧行为不变 |
| P3 | tree-sitter / wp-editor / wp-station / docs | 对应仓 | 解析与高亮一致 |

---

## 13. 风险与缓解

| 风险 | 缓解 |
|---|---|
| `static` finalize 拆分影响现有静态块 | P0 先加“单 item 走原路径”回归测试，再抽公共函数 |
| matcher 归一化改变 tie 行为 | 新增归一化冲突检测，保留最长匹配；等长 tie 报 Error 而非静默 |
| 输出放大导致统计/容量误判 | ingress/egress 分开计数；文档标注 N 倍关系 |
| `[[` 与 `take_wild_key` 的 `[` 重叠 | item 循环前置 `peek_str("[[")`，并加“body target 不得以 `[[` 开头”校验 |
| 工具链漂移 | 文法/字符集集中到一份 spec，tree-sitter 与 runtime 共用 |

---

## 14. 决策记录（ADR）

1. `.` 仅作 `set.item` 限定符，set 名与 item key 禁止 `.`。
2. item 头使用 `[[key]]`。
3. `sink_group.oml` 可命中 set 或 `set.item`；不同 item 可分属不同 group，同一个 item 只能属于一个 group。
4. 输出身份使用限定名；旧文件隐式 item 的限定名 = set 名。
5. 不引入全局开关，多输出由 `[[...]]` 显式触发。

---

## 附录：现有代码位置

| 主题 | 文件 |
|---|---|
| OML 文件/模型解析 | `crates/wp-oml/src/parser/oml_conf.rs` |
| 分隔符 / 关键字 | `crates/wp-oml/src/parser/keyword.rs` |
| 模型加载 | `crates/wp-oml/src/core/model/object.rs` |
| 模型类型 | `crates/wp-oml/src/language/types/model.rs` |
| 注释处理 | `wp-primitives/src/comment.rs` |
| 离线校验 | `crates/wp-proj/src/models/oml.rs` |
| 资源加载/索引 | `src/resources/core/manager/loading.rs`、`indexing.rs` |
| 冲突检测 | `src/resources/core/manager/conflicts.rs`、`src/facade/check.rs` |
| 运行期分发 | `src/sinks/routing/dispatcher/oml.rs`、`mod.rs` |
| 输出 meta/切批 | `src/sinks/runtime/manager.rs` |
