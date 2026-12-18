# Schema 语义对照账本（cordis-rs · M2）

> 状态：**v0.2**（2026-12-18）。[parity.md](parity.md) §6 开放问题 O5 那块空白的对照账本；v0.1 起头（12 条已确认 / 7 条待补），v0.2 给每行加「Rust 落法」列并把 7 条待补的处置写清。
> 上游基线：deepseek-harness `d87fa15ef2c744cab21b4684eb7bd3d882c36a39`（`vendor/schemastery/src/index.ts` 962 行；`vendor/README.md` 的 P7 / P8）。
> 下表的行号一律指这个基线的 `vendor/schemastery/src/index.ts`。
> 「Rust 落法」来自 M2 技术方案 `docs/tech/m2-config-loader-design-v1.0.md` §6.1 / §6.2 与它的附录 A；本页只登记语义与落法定型，不写实现代码。

## 0 怎么用

- 每行一条语义：dsh 行为 → 来源符号 → 参照用例 → 挂到 M2 哪条 parity 条目 → Rust 侧怎么落。
- 覆盖判据：[parity.md](parity.md) 的 K10 / K11 / L1 / L3 / L12 五条里出现的 schema 语义，都要在本页有一行；缺行就是缺验收。
- 补法：M2 施工时发现新的语义差异，就地加一行并写日期；不另开文件、不改 [parity.md](parity.md) 里那五条的处置。
- 「待补」不是「以后再说」：S14 / S15 / S16 已在 v0.2 落结论，**S13 / S17 / S18 / S19 必须随 M2 的实现同批提交**；缺行不算该工作项完成。

## 1 已确认语义（源码与用例都指得到）

| # | 语义 | dsh 行为（要点） | 来源 | 参照用例 | 挂到哪条 | Rust 落法 |
|---|---|---|---|---|---|---|
| S1 | 默认值填充 | 输入为空时：`required` 抛 `missing required value`；否则取 `meta.default` 克隆后继续解析；`intersect` 自身没默认值时沿 `list[0]` 找；都没有就保留空值原样返回。 | index.ts:533-543 | volatile-config.spec.ts；loader-config-diff.spec.ts | K10 | `schema::resolve` 第 3 步；默认值存 `SchemaMeta.default: Option<Value>`；「空」是 `Value::Null`（Rust 没有 undefined；缺键与 null 的区分靠 object 解析的「键在不在」，见 S5） |
| S2 | 校验失败报错 | 路径前缀 `$` 起头，字段 `.key`、索引 `[i]`、符号 `[Symbol()]`；消息主体如 `expected array but got ...`。 | index.ts:218-234 | cordis-config-access.spec.ts（4 条） | K10 | `ValidationError{issues: Vec<Issue{message,path}>}`；路径段 `Key(String) / Index(usize)`；`Display` 拼 `$.` / `[i]`；字典键路径用 `[<key>]` 代替 symbol 形态 |
| S3 | `loose` | schema 级开关：解析器抛错时返回 `meta.default` 而不是抛。 | index.ts:548-553 | loader-config-diff.spec.ts | L1 | `SchemaMeta.loose`；`resolve` 第 5 步兜底；loose 是**节点级**，不继承 |
| S4 | `autofix` | 只在调用方传 `autofix` 时生效：属性解析失败就删掉该键、用默认值顶上（volatile 字段顶的是引用）。 | index.ts:758-771 | volatile-config.spec.ts | K11 / L3 | `ResolveOptions.autofix`；只在 object / array 的属性位置生效；volatile 字段补的是一个**新 `Volatile` 引用**（包默认值） |
| S5 | 未知字段保留 | `object` 在非 strict 时把 schema 没声明的键原样并回结果；`tuple` 多出来的元素保留。 | index.ts:805-823、797-803 | cordis-loader-rc9.spec.ts | L1 / L2（entry 未知字段保留） | object 解析产出「声明键在前 + 未声明键按输入序」；未声明值存共享的 `ConfigValue`（§6.7）；tuple 尾部多余元素原样保留 |
| S6 | 字典键解析 | `dict` 的键也过一遍 `sKey` 校验；strict 时跳过非法键，否则抛。 | index.ts:779-795 | — | L2 | `SchemaNode::Dict{inner,key}`；键走同一个 `resolve`（path 段 `<key>`）；strict 来自 `ResolveOptions.strict` |
| S7 | `union` | 按 `list` 顺序试，第一个成功的返回；全失败抛 `expected <A\|B> but got <json>`，各分支的错误收进 messages。 | index.ts:825-835 | — | K10 | 顺序试、首个成功即返；全失败抛同一句式；各分支错误**只进内部诊断**（debug 日志），不进 issues |
| S8 | `intersect` | 每项按 strict 解析；对象 merge、标量不等就报错；非 strict 时把输入里的额外键并回来。 | index.ts:837-855 | — | K10 | 各支强制 `strict = true`；object merge 是「先到先得」（已有键不被后支覆盖）；标量不等报错；非 strict 时把输入额外键并回 |
| S9 | `transform` | 先 strict 解析内层；`preserve` 为真只回调结果，否则同时回调「结果」和「适配后值」——后者才是回写形状。 | index.ts:857-873 | loader-volatile-update.spec.ts（回写形状） | L12 | `SchemaNode::Transform{inner, callback, preserve}`；**回写形状**取解析产出里「可序列化值」那一份，不参与 volatile 比较 |
| S10 | `simplify`（回写形状） | volatile 先 `.get()` 解引用；与默认值 deepEqual 就返回 null（等于默认的字段不落盘）；object / dict 递归且丢掉空值；array / tuple 逐项；intersect 各支合并；union 取第一个能解析的分支递归。 | index.ts:422-458 | loader-volatile-update.spec.ts「reloads real YAML and persists plain values…」 | L12 | `schema::simplify(schema, value) -> Option<Value>`（`None` 表示不落盘，**不用 null 哨兵**，D-M2-06）；volatile 节点先取快照值再按普通字段简化；dict 的默认比较口径是「缺键等价于 null」 |
| S11 | volatile 标记与路径约束 | `volatile()` 只能包一层（重复包抛 TypeError）；解析时先剥掉标志解析、成功再把值包成引用；`validateVolatileSchema` 要求 volatile 字段必须在固定对象路径上——祖先 volatile、union / tuple 成员、数组（`*`）、字典值（`*`）、字典键（`<key>`）下都不允许再出现 volatile。 | index.ts:480-483、521-530、488-509 | volatile-config.spec.ts（10 条） | K11 | `Volatile<T>` 类型（`T: Clone + Serialize + DeserializeOwned`）；重复包在类型层写不出（`Volatile<Volatile<T>>` 编译不过），运行期仍由路径校验兜底；包不上按 `ValidationError` 报 |
| S12 | schema 级 `lazy` | `type:'lazy'` 解析时走 `schema.inner`（延迟构造）；volatile 路径校验对 lazy 有例外，只有内层带 `kSchema` 才深入。 | index.ts:640-647、501 | — | K10（注意：这不是「惰性配置解析」，两条别混） | `SchemaNode::Lazy{build, cell}`（记忆化）；首次解析时构造并补一次 volatile 路径校验；fiber 层的「惰性配置解析」是 K10 的另一件事 |

## 2 待补（v0.2 的处置）

| # | 待补项 | v0.2 处置 |
|---|---|---|
| S13 | 错误消息全文（S2 只记了路径格式） | **施工时补齐**：把 `resolve` 每个失败点的消息逐条抄进表（`expected … but got …` / `missing required value` / `expected <A\|B> …` / `volatile fields require …`）；另加一行记「与 JS 的差异」——值打印用 serde_json，数字与转义口径不同 |
| S14 | 内建类型取舍：`date` / `regexp` / `buffer` / `bitset` / `natural` / `percent` / `function` / `is` | **已定（v0.2）**：不做。理由：这些是 JS 值形态与表单角色的糖；配置值只来自 YAML / JSON；需要时用 `Transform` 或手写 `Schema` |
| S15 | `Schema.extend` 自定义类型 | **已定（v0.2）**：不支持；自定义类型走 `impl Schema`（编译期，无全局可变状态） |
| S16 | 元数据字段的去留 | **已定（v0.2）**：保留 default / required / volatile / loose / min / max / step / pattern / description / link / comment / hidden / deprecated / experimental / role；不做 i18n / collapse / extra / badges（M2 与 M3 没有消费者） |
| S17 | 开关交互矩阵：`loose` × `autofix` × `required` × 默认值 | **口径已定（设计 §6.1 的矩阵表）**；施工时按矩阵逐格补行为断言（S-SCH-06） |
| S18 | 与选项校验的合并口径：`EntryValidationError` / `formatIssues` / `formatLocation`（L1）与这里的 `ValidationError` 是两套形状 | **口径已定（设计 §7.3）**：不合并（一个管配置值、一个管配置行）；施工时把理由与两条用例补成行 |
| S19 | `strict` 的触发面：谁传、什么时候为真 | **口径已定（v0.2）**：resolve 入口参数默认 false；`intersect` / `transform.inner` 强制 true；`dict` / `tuple` 的 strict 只决定「跳过还是抛 / 保留多余元素」；**无 schema 级 strict 开关** |

## 2.1 Rust 侧约束（不是 dsh 语义，是本实现的约定）

| # | 语义 | 说明 | 挂到哪条 |
|---|---|---|---|
| S20 | `Volatile<T>` 的约束 | `T: Clone + Serialize + DeserializeOwned + 'static`；快照 `Rc<T>` 不可变；只能由内核经类型擦除句柄换值；等值按序列化后的 JSON 值比较（D-M2-05） | K11 |
| S21 | 配置值的共享语义 | `Rc` 共享保留别名身份（两条写回路径的别名策略靠它）；整数与浮点分开存（`1` 与 `1.0` 不互变，与 JS 的 number 不同）；到 schema / 插件的边界显式转 `Value`。**落点（m2_dev_yaml）**：`crates/cordis-loader/src/value.rs` 的 `ConfigValue`（`Str(Rc<str>)` / `Array(Rc<Vec<_>>)` / `Object(Rc<ConfigObject>)`）与 `identity()`；两条写回路径是 `crates/cordis-loader/src/emit.rs` 的 `stringify_entries`（共享节点写全）与 `dump_include`（`&anchor` / `*alias`），同一个 `stringify` + `AliasPolicy` 一个开关（D-M2-19）。**用例**：`tests/value.rs::shared_nodes_share_identity`、`integer_and_float_are_distinct_values`；`tests/yaml.rs::alias_shares_the_anchored_node`；`tests/emit.rs::stringify_entries_never_outputs_aliases`、`dump_include_keeps_shared_nodes_as_anchor_and_alias` | L8、L12 |
| S22 | `simplify` 的「不落盘」表达 | `Option<Value>::None` 表示不写进文件（不是 null）；写回层据此删键 | L12 |

## 3 复现与证据

- 上游源码：deepseek-harness，基线 commit `d87fa15ef2c744cab21b4684eb7bd3d882c36a39`（`vendor/schemastery/src/index.ts`）。
- 12 条已确认语义都是读源码得出的（静态分析）；**未执行任何上游测试**——参照用例只用来指明「这条语义在 dsh 那边被哪些 spec 断言」，具体用例数见 [parity.md](parity.md) §8 的测试来源表。
- 与 [parity.md](parity.md) 的分工：parity 管「这条能力怎么处置（必须 / 可改形态 / 不适用 / 不要）」；本页只管「配置 schema 的逐条语义」，处置仍以 parity 为准。

## 4 变更记录

- 2026-12-18：**v0.2**。每行加「Rust 落法」列；7 条待补里 S14 / S15 / S16 / S19 落结论，S13 / S17 / S18 写明「随实现同批补齐、缺行不算完成」；新增 §2.1 三条 Rust 侧约束（S20–S22）。依据 `docs/tech/m2-config-loader-design-v1.0.md` §6.1 / §6.2 与附录 A。
- 2026-12-18：v0.1 起头。12 条已确认语义 + 7 条待补；上游基线 `d87fa15e`；负责人同日定「起头 + 边做边补」（issue #3 的交付物里登记本页）。
