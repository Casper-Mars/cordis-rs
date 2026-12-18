# Schema 语义对照账本（cordis-rs · M2）

> 状态：**v0.2**（2026-12-18，施工补齐）。[parity.md](parity.md) §6 开放问题 O5 那块空白的对照账本；v0.1 起头（12 条已确认 / 7 条待补），v0.2 给每行加「Rust 落法」列并把 7 条待补的处置写清；**同日施工补齐 S13 / S17 / S18 / S19，S10 的 dict 默认比较口径按 dsh 源码改准为 strict，新增 S23 / S24；结构评审返工后新增 S25 / S26，S10 补记 object 回写丢弃未声明键**（见 §1 与 §2.1）。
> 上游基线：deepseek-harness `d87fa15ef2c744cab21b4684eb7bd3d882c36a39`（`vendor/schemastery/src/index.ts` 962 行；`vendor/README.md` 的 P7 / P8）。
> 下表的行号一律指这个基线的 `vendor/schemastery/src/index.ts`。
> 「Rust 落法」来自 M2 技术方案 `docs/tech/m2-config-loader-design-v1.0.md` §6.1 / §6.2 与它的附录 A；本页只登记语义与落法定型，不写实现代码。

## 0 怎么用

- 每行一条语义：dsh 行为 → 来源符号 → 参照用例 → 挂到 M2 哪条 parity 条目 → Rust 侧怎么落。
- 覆盖判据：[parity.md](parity.md) 的 K10 / K11 / L1 / L3 / L12 五条里出现的 schema 语义，都要在本页有一行；缺行就是缺验收。
- 补法：M2 施工时发现新的语义差异，就地加一行并写日期；不另开文件、不改 [parity.md](parity.md) 里那五条的处置。
- 「待补」不是「以后再说」：S14 / S15 / S16 已在 v0.2 落结论，S13 / S17 / S18 / S19 已随实现同批补齐（2026-12-18，见 §1）。

## 1 已确认语义（源码与用例都指得到）

| # | 语义 | dsh 行为（要点） | 来源 | 参照用例 | 挂到哪条 | Rust 落法 |
|---|---|---|---|---|---|---|
| S1 | 默认值填充 | 输入为空时：`required` 抛 `missing required value`；否则取 `meta.default` 克隆后继续解析；`intersect` 自身没默认值时沿 `list[0]` 找；都没有就保留空值原样返回。 | index.ts:533-543 | volatile-config.spec.ts；loader-config-diff.spec.ts | K10 | `schema::resolve` 第 3 步；默认值存 `SchemaMeta.default: Option<Value>`；「空」是 `Value::Null`（Rust 没有 undefined；缺键与 null 的区分靠 object 解析的「键在不在」，见 S5） |
| S2 | 校验失败报错 | 路径前缀 `$` 起头，字段 `.key`、索引 `[i]`、符号 `[Symbol()]`；消息主体如 `expected array but got ...`。 | index.ts:218-234 | cordis-config-access.spec.ts（4 条） | K10 | `ValidationError{issues: Vec<Issue{message,path}>}`；路径段 `Key(String) / Index(usize)`；`Display` 拼 `$.` / `[i]`；字典键路径用 `[<key>]` 代替 symbol 形态（路径渲染与 dsh 的差异见 S26） |
| S3 | `loose` | schema 级开关：解析器抛错时返回 `meta.default` 而不是抛。 | index.ts:548-553 | loader-config-diff.spec.ts | L1 | `SchemaMeta.loose`；`resolve` 第 5 步兜底；loose 是**节点级**，不继承 |
| S4 | `autofix` | 只在调用方传 autofix 时生效：属性解析失败就删掉该键、用默认值顶上（volatile 字段顶的是引用）。 | index.ts:758-771 | volatile-config.spec.ts | K11 / L3 | `ResolveOptions.autofix`；只在 object / array 的属性位置生效；volatile 字段补的是一个**新 `Volatile` 引用**（包默认值） |
| S5 | 未知字段保留 | `object` 在非 strict 时把 schema 没声明的键原样并回结果；`tuple` 多出来的元素保留。 | index.ts:805-823、797-803 | cordis-loader-rc9.spec.ts | L1 / L2（entry 未知字段保留） | object 解析产出「声明键在前 + 未声明键按输入序」；未声明值存共享的 `ConfigValue`（§6.7）；tuple 尾部多余元素原样保留 |
| S6 | 字典键解析 | `dict` 的键也过一遍 `sKey` 校验；strict 时跳过非法键，否则抛。 | index.ts:779-795 | — | L2 | `SchemaNode::Dict{inner,key}`；键走同一个 `resolve`（path 段 `<key>`）；strict 来自 `ResolveOptions.strict` |
| S7 | `union` | 按 `list` 顺序试，第一个成功的返回；全失败抛 `expected <A\|B> but got <json>`，各分支的错误收进 messages。 | index.ts:825-835 | — | K10 | 顺序试、首个成功即返；全失败抛同一句式；各分支错误**只进内部诊断**（debug 日志），不进 issues |
| S8 | `intersect` | 每项按 strict 解析；对象 merge、标量不等就报错；非 strict 时把输入里的额外键并回来。 | index.ts:837-855 | — | K10 | 各支强制 `strict = true`；object merge 是「先到先得」（已有键不被后支覆盖）；标量不等报错；非 strict 时把输入额外键并回 |
| S9 | `transform` | 先 strict 解析内层；`preserve` 为真只回调结果，否则同时回调「结果」和「适配后值」——后者才是回写形状。 | index.ts:857-873 | loader-volatile-update.spec.ts（回写形状） | L12 | `SchemaNode::Transform{inner, callback, preserve}`；**回写形状**取解析产出里「可序列化值」那一份，不参与 volatile 比较 |
| S10 | `simplify`（回写形状） | volatile 先 `.get()` 解引用；与默认值 `deepEqual(value, default, type === 'dict')` 就返回 null（等于默认的字段不落盘；**dict 节点用 strict 比较**：缺键 ≠ null，其它节点用 non-strict：缺键 ≡ null）；object / dict 递归且丢掉空值；array / tuple 逐项；intersect 各支合并；union 取第一个能解析的分支递归。 | index.ts:422-458 | loader-volatile-update.spec.ts「reloads real YAML and persists plain values…」 | L12 | `schema::simplify(schema, value) -> Option<Value>`（`None` 表示不落盘，**不用 null 哨兵**，D-M2-06）；volatile 节点先取快照值再按普通字段简化。**2026-12-18 改准**：dict 节点的默认比较按 dsh 源码改成 strict（`deepEqual(value, default, type === 'dict')`，缺键 ≠ null），此前误记为「缺键等价于 null」；其它节点仍是非 strict 口径（`simplify::json_eq(…, strict)` 的 `strict` 由节点形状决定）；**object 节点回写会丢掉 schema 未声明的键**（S5 的未知字段不进回写形状；dsh 对没有 schema 的键产出 null 后丢弃；`schema/mod.rs` 的回写例子与 `tests/schema.rs` 的 S-SCH-05 有断言） |
| S11 | volatile 标记与路径约束 | `volatile()` 只能包一层（重复包抛 TypeError）；解析时先剥掉标志解析、成功再把值包成引用；`validateVolatileSchema` 要求 volatile 字段必须在固定对象路径上——祖先 volatile、union / tuple 成员、数组（`*`）、字典值（`*`）、字典键（`<key>`）下都不允许再出现 volatile。 | index.ts:480-483、521-530、488-509 | volatile-config.spec.ts（10 条） | K11 | `Volatile<T>` 类型（`T: Clone + Serialize + DeserializeOwned`）；重复包在类型层写不出（`Volatile<Volatile<T>>` 编译不过），运行期仍由路径校验兜底；包不上按 `ValidationError` 报 |
| S12 | schema 级 `lazy` | `type:'lazy'` 解析时走 `schema.inner`（延迟构造）；volatile 路径校验对 lazy 有例外，只有内层带 `kSchema` 才深入。 | index.ts:640-647、501 | — | K10（注意：这不是「惰性配置解析」，两条别混） | `SchemaNode::Lazy{build, cell}`（记忆化）；首次解析时构造并补一次 volatile 路径校验；fiber 层的「惰性配置解析」是 K10 的另一件事 |
| S13 | 错误消息全文（`resolve` 的每个失败点） | 消息主体是 dsh 的英文原文（不翻译）；路径前缀由 `ValidationError` 的 `Display` 统一加（`$.key` / `[i]` / `[<key>]` / `[*]`）。失败点与消息：① 空输入且 `required` → `missing required value`（先于默认值）；② `never` → `expected nullable but got <json>`；③ `const` 不等 → `expected <const> but got <json>`；④ 字符串位置不是字符串（含 dict 键改名结果不是字符串）→ `expected string but got <json>`；⑤ 数字位置不是数字 → `expected number but got <json>`；⑥ 越界 → `expected number <= <max> but got <num>` / `expected number >= <min> but got <num>`；⑦ 步长不满足 → `expected number multiple of <step> but got <json>`；⑧ 字符串长度越界 → `expected string length <= <max> but got <len>` / `>= <min>`；⑨ 布尔位置不是布尔 → `expected boolean but got <json>`；⑩ object / dict 位置不是对象 → `expected object but got <json>`；⑪ array / tuple 位置不是数组 → `expected array but got <json>`；⑫ 数组长度越界 → `expected array length <= <max> but got <len>` / `>= <min>`；⑬ union 全分支失败 / intersect 分支类型不一致或标量不等 → `expected <A\|B> but got <json>`（`<A\|B>` 是 `type_string(false)`）；⑭ volatile 位置不合法 → `volatile fields require a fixed object path without an enclosing volatile field`；⑮ `transform` 回调自己返回的 `ValidationError` 原样保留消息，只由解析器补路径（`attach_path`）。 | index.ts:218-234、533-543、747-873、488-509 | cordis-config-access.spec.ts（4 条）；S-SCH-02 | K10 / L1 | `schema::resolve`（`crates/cordis-core/src/schema/resolve.rs`）逐条照抄上述英文句式；路径拼法见 S2；值打印口径见 S24；测试见 `crates/cordis-core/tests/schema.rs`（S-SCH-02 与各 S-SCH 用例）与 `tests/derive_config.rs`（`expected number <= 10 but got 11` / `multiple of 2`） |
| S17 | 开关交互矩阵（`loose` × `autofix` × `required` × 默认值） | 四格：① `loose` 关 × `autofix` 关 → 抛 `ValidationError`（带路径），candidate 整体失败；② `loose` 关 × `autofix` 开 → **属性位置**（object 字段 / array 元素 / tuple 元素 / dict 值）解析失败：删该键、用默认值顶上（volatile 字段顶的是新引用，S4）；**节点级**失败仍抛；③ `loose` 开 × `autofix` 关 → 该节点返回它的默认值（不抛），父层继续；④ `loose` 开 × `autofix` 开 → 先走属性级 autofix 的路径，autofix 兜不住的错由节点级 loose 顶默认值；volatile 内层 loose 兜底后仍包成引用（路径记账在）。两条固定交互：`required` 命中空输入时**先于**默认值抛 `missing required value`（默认值不救；但属性位置的 autofix 可以把 required 失败一并兜住、删键顶默认）；默认值与 simplify 的交互是「等于默认的字段不落盘」（S10）。 | index.ts:548-553、758-771、533-543 | loader-config-diff.spec.ts；volatile-config.spec.ts；S-SCH-06 | K10 / K11 / L3 | `ResolveOptions{loose, autofix}`（`ResolveOptions.loose` 是调用方显式放行的通道，缺省 false）；`SchemaMeta.loose` 是节点级开关、不继承；`Accum::property` 做属性级 autofix（volatile 属性记路径 + 顶默认值），`resolve_node` 第 5 步做节点级 loose 兜底；`required` 检查在 `resolve_node` 第 3 步、早于取默认值。测试：`crates/cordis-core/tests/schema.rs` 的 `s_sch_06_*`（四格逐格 + 两条固定交互） |
| S18 | 与选项校验的合并口径（两套形状不合并） | `ValidationError`（值校验，本表）与 `EntryValidationError`（选项校验，L1 的 `validateOptions` / `formatIssues` / `formatLocation`）是两套形状：值路径是 `key` / `[i]` / `[<key>]`，`Display` 以 `$` 起头，默认没有源位置（loader 的 `trace_validation` 补 `file:line:col`，标题 `invalid config:`）；选项路径是 `PropertyKey` 序列、消息里点分打印，配 `formatIssues` + `Locate`，标题 `invalid entry options`。**不合并**：一个管配置**值**不合法（激活 / 更新失败，候选失败不污染 running 值），一个管配置**行**的选项不合法（L1：校验先于树变更、失败无副作用）；合并会让「树没改」与「fiber 配置没换」这两种失败分不开。 | —（Rust 侧口径，设计 §7.3） | S-SCH-02 / S-LD-01 | K10 / L1 | `cordis_core::schema::ValidationError{issues: Vec<Issue{message, path}}}`（本表的值校验形状，已落）；`EntryValidationError` 属 `cordis-loader` 的 entry 选项校验（随 loader 实现段落地），两者不互相转换、不共用类型。测试：`crates/cordis-core/tests/schema.rs`（值路径 `$.a` / `[i]` / `[<key>]`）；选项校验用例 S-LD-01 在 loader 实现段 |
| S19 | `strict` 的触发面 | 谁传、什么时候为真：`resolve` 入口参数 `ResolveOptions.strict` 默认 `false`（保留未知字段）；`intersect` 的每一支强制 `true`（之后外层非 strict 时把输入里的额外键并回）；`transform` 的 `inner` 强制 `true`；`dict` 的 `strict` 只决定非法键「跳过（strict）还是抛」；`tuple` 的 `strict` 决定「多余元素是否保留（非 strict 保留）」；`object` 的 `strict` 决定未声明键是否并回；`union` 把 `strict` 原样传给各分支；`lazy` 把 `strict` 传给内层。**没有 schema 级 strict 开关，也没有 `strict()` 构造器**（S19 的口径：strict 只在 intersect / transform 内部与 resolve 入口参数上出现）。 | index.ts:805-823、797-803、837-855、857-873、779-795 | — | K10 | `ResolveOptions.strict`（`schema::resolve`）；`SchemaMeta` 无 strict 字段；`resolve_kind` 各分支按要求传 `strict`：`resolve_object` / `resolve_dict` / `resolve_tuple` / `resolve_union` 透传，`resolve_intersect` 分支传 `true`、尾部按调用方 strict 并回，`resolve_transform` 内层传 `true`，`resolve_lazy` 透传。测试：`crates/cordis-core/tests/schema.rs` 的 S-SCH-03 / S-SCH-04 |

## 2 待补（v0.2 的处置）

| # | 待补项 | v0.2 处置 |
|---|---|---|
| S13 | 错误消息全文（S2 只记了路径格式） | **已补齐（2026-12-18）**：`resolve` 每个失败点的消息逐条抄进 §1 的 S13 行；「与 JS 的差异」（值打印用 serde_json）记在 S24 行 |
| S14 | 内建类型取舍：`date` / `regexp` / `buffer` / `bitset` / `natural` / `percent` / `function` / `is` | **已定（v0.2）**：不做。理由：这些是 JS 值形态与表单角色的糖；配置值只来自 YAML / JSON；需要时用 `Transform` 或手写 `Schema` |
| S15 | `Schema.extend` 自定义类型 | **已定（v0.2）**：不支持；自定义类型走 `impl Schema`（编译期，无全局可变状态） |
| S16 | 元数据字段的去留 | **已定（v0.2）**：保留 default / required / volatile / loose / min / max / step / pattern / description / link / comment / hidden / deprecated / experimental / role；不做 i18n / collapse / extra / badges（M2 与 M3 都没有消费者） |
| S17 | 开关交互矩阵：`loose` × `autofix` × `required` × 默认值 | **已补齐（2026-12-18）**：四格 + 两条固定交互写进 §1 的 S17 行，行为断言 S-SCH-06 在 `crates/cordis-core/tests/schema.rs` |
| S18 | 与选项校验的合并口径：`EntryValidationError` / `formatIssues` / `formatLocation`（L1）与这里的 `ValidationError` 是两套形状 | **已补齐（2026-12-18）**：不合并的理由、路径形态与两条用例写进 §1 的 S18 行（`EntryValidationError` 随 loader 实现段落地） |
| S19 | `strict` 的触发面：谁传、什么时候为真 | **已补齐（2026-12-18）**：逐分支的触发面写进 §1 的 S19 行（resolve 入口默认 false；`intersect` / `transform.inner` 强制 true；`dict` / `tuple` 的 strict 只决定「跳过还是抛 / 保留多余元素」；**无 schema 级 strict 开关**） |

## 2.1 Rust 侧约束（不是 dsh 语义，是本实现的约定）

| # | 语义 | 说明 | 挂到哪条 |
|---|---|---|---|
| S20 | `Volatile<T>` 的约束 | `T: Clone + Serialize + DeserializeOwned + 'static`；快照 `Rc<T>` 不可变；只能由内核经类型擦除句柄换值；等值按序列化后的 JSON 值比较（D-M2-05） | K11 |
| S21 | 配置值的共享语义 | `Rc` 共享保留别名身份（两条写回路径的别名策略靠它）；整数与浮点分开存（`1` 与 `1.0` 不互变，与 JS 的 number 不同）；到 schema / 插件的边界显式转 `Value` | L8、L12 |
| S22 | `simplify` 的「不落盘」表达 | `Option<Value>::None` 表示不写进文件（不是 null）；写回层据此删键 | L12 |
| S23 | `pattern` 只存元数据、不执行 | `SchemaMeta.pattern: Option<String>` 保留（S16 决定保留），`resolve` 的字符串分支**不执行**正则匹配（长度仍按 UTF-16 code units 检查）；理由：`cordis-core` 的依赖边界是 std + futures trait + serde / serde_json + `cordis-core-macros`（AGENTS.md §3 的 `cargo tree -p cordis-core -e normal` 门禁），没有正则引擎，M2 不新增 regex 依赖。需要正则约束的插件自己用 `Transform` 或手写校验。`#[derive(Config)]` 的 `#[config(pattern = "…")]` 只落 `SchemaMeta.pattern`。测试：`crates/cordis-core/tests/derive_config.rs`（大写也通过） | K10 / L1 |
| S24 | 与 JS 的差异：值打印用 serde_json | `resolve` 消息里的值 `<json>` / `<num>` 一律用 `serde_json::Value` 的 `Display`（如 `expected string but got 1`、`expected string but got "x"`）；dsh 用 JS 字符串模板（字符串不加引号、对象打 `[object Object]`），数字的 `1.0` 与 `1`、Unicode 转义等极端情况也不保证字节一致。**不追求字节一致**（设计 §6.1 的「与 JS 的已知差异」）；消息主体句式仍照 S13 | K10（S13 的配套差异记录） |
| S25 | `#[derive(Config)]` 生成的方法切分（与设计 §1.3.1 原文的偏离） | dsh 无对应（Rust 侧实现决定）：设计 §1.3.1 原文写「derive 生成 `schema()` / `volatile_refs()` / `simplify()`；`validate` 与 `to_raw` 由 schema + serde 走默认实现」——这与实现相反。实际：`Config` trait 没有 `DeserializeOwned` 约束（M1 手写 impl 与 `impl Config for Value` 不改也要编），trait 的 `validate` 默认实现只能报「未实现」错误、`to_raw` 默认返回 `Value::Null`，所以 **derive 生成 `schema()` / `validate()`（`schema::resolve` + serde 反序列化）/ `to_raw()`（serde 序列化）/ `volatile_refs()`，`simplify()` 走 trait 默认实现**（`schema::simplify(&Self::schema(), &self.to_raw())`）。设计 §1.3.1 正文与 D-M2-03 已同步改准（2026-12-18）；之前那句是设计正文与实现不一致，不是实现错 | — | — | K10 | 实现：`crates/cordis-core-macros/src/lib.rs`（生成的 `impl Config`）；trait 默认：`crates/cordis-core/src/config.rs`；测试：`crates/cordis-core/tests/derive_config.rs` 的 `derive_round_trip_validate_to_raw_validate_is_stable` 与 `tests/schema.rs` 的 S-SCH-08 |
| S26 | 与 JS 的差异：错误路径渲染 | Rust 的路径段显示为 `$.key`（对象字段）/ `[i]`（数组 / 元组 / union 成员）/ `[<key>]`（字典键占位，代替 symbol）/ `[*]`（通配，只出现在 volatile 路径校验的路径里）；dsh 的路径段是 `.key` / `.0`（下标）/ `.<key>`（字典键）/ `.*`（通配）形态。另一处差异：**dict 键校验失败时 Rust 比 dsh 多一段 `[<key>]`**（`resolve.rs` 的 `resolve_dict` 把键失败报在 `path.<key>` 即 `$... [<key>]`），dsh 报在值的位置。上游 spec 只断言消息子串，不影响对账；实现保持现状，用例断言 Rust 形状（`tests/schema.rs` 的 S-SCH-02 / S-SCH-07 与 `tests/derive_config.rs` 的路径断言） | — | — | K10 / L1 | `crates/cordis-core/src/schema/error.rs`（`PathSeg` 的 `Display` / `ConfigPath`）；`resolve.rs` 的 `resolve_dict` 键路径用 `PathSeg::DictKey`；路径口径见 S2 |

## 3 复现与证据

- 上游源码：deepseek-harness，基线 commit `d87fa15ef2c744cab21b4684eb7bd3d882c36a39`（`vendor/schemastery/src/index.ts`）。
- 12 条已确认语义都是读源码得出的（静态分析）；**未执行任何上游测试**——参照用例只用来指明「这条语义在 dsh 那边被哪些 spec 断言」，具体用例数见 [parity.md](parity.md) §8 的测试来源表。
- 与 [parity.md](parity.md) 的分工：parity 管「这条能力怎么处置（必须 / 可改形态 / 不适用 / 不要）」；本页只管「配置 schema 的逐条语义」，处置仍以 parity 为准。
- Rust 侧落点：`crates/cordis-core/src/schema/`（`resolve.rs` / `simplify.rs` / `node.rs` / `volatile.rs` / `error.rs` / `diff.rs` / `schema_trait.rs`）与 `crates/cordis-core-macros/`（`#[derive(Config)]`）；行为用例在 `crates/cordis-core/tests/schema.rs` / `volatile_config.rs` / `config_diff.rs` / `derive_config.rs`。

## 4 变更记录

- 2026-12-18：**结构评审返工**。新增 S25（derive 生成的方法切分与设计 §1.3.1 原文的偏离，设计正文与 D-M2-03 已同步改准）与 S26（错误路径渲染与 dsh 的差异：`[i]` / `[<key>]` / `[*]` 与 dsh 的 `.0` / `.<key>` / `.*`，dict 键校验失败多一段 `[<key>]`）；S10 补记「object 回写会丢掉 schema 未声明的键」。依据结构评审（2 major + 8 minor）与 `crates/cordis-core/src/schema/` 的实现。
- 2026-12-18：**施工补齐**（cordis-core::schema 实现段）。补 S13（`resolve` 失败点消息逐条）/ S17（开关矩阵四格 + 两条固定交互）/ S18（两套校验形状不合并）/ S19（`strict` 触发面）四行并更新 §2 待补表的处置；**S10 的 dict 默认比较按 dsh 源码 `deepEqual(value, default, type === 'dict')` 改准为 strict**（缺键 ≠ null），实现与测试同步改准；新增 S23（`pattern` 只存元数据不执行，依赖边界没有正则引擎）与 S24（与 JS 的差异：值打印用 serde_json）。依据 `docs/tech/m2-config-loader-design-v1.0.md` §6.1 与 `crates/cordis-core/src/schema/` 的实现。
- 2026-12-18：**v0.2**。每行加「Rust 落法」列；7 条待补里 S14 / S15 / S16 / S19 落结论，S13 / S17 / S18 写明「随实现同批补齐、缺行不算完成」；新增 §2.1 三条 Rust 侧约束（S20–S22）。依据 `docs/tech/m2-config-loader-design-v1.0.md` §6.1 / §6.2 与附录 A。
- 2026-12-18：v0.1 起头。12 条已确认语义 + 7 条待补；上游基线 `d87fa15e`；负责人同日定「起头 + 边做边补」（issue #3 的交付物里登记本页）。
