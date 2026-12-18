# schema 语义对照账本（Schemastery → cordis-core::schema）v0.2

> 状态：v0.2 · 2026-12-18 · 上游基线 deepseek-harness `d87fa15`（行号指 `vendor/schemastery/src/index.ts`，962 行）
> 挂载点：`docs/parity.md` 的 K10 / K11 / L1 / L3 / L12 · 设计依据：`docs/tech/m2-config-loader-design-v1.0.md` §6.1 / §6.2 / 附录 A
> 来源：v0.1 起头版（2026-12-18）逐行保留；本版为每行加「Rust 落法」列，并把 7 条待补的处置写清。

**使用口径（写进文件头，三条）**：

1. parity 的 K10 / K11 / L1 / L3 / L12 五条里出现的 schema 语义，都必须在本表有一行；缺行说明漏了一条语义。
2. **施工时发现新差异，就地加一行**（编号往下续），不另开文档、不攒到最后。
3. 「待补」不是「以后再说」：S14 / S15 / S16 本方案已定（写进 v0.2），S13 / S17 / S18 / S19 必须随实现同批提交；缺行不算该工作项完成。

**v0.2 起头版（12 条已知语义 + Rust 落法）**

| # | 语义 | dsh 行为（要点） | 来源 | 参照用例 | 挂到哪条 | Rust 落法 |
| --- | --- | --- | --- | --- | --- | --- |
| S1 | 默认值填充 | 输入为空：required 抛 missing required value；否则取 meta.default 克隆后继续解析；intersect 自身没默认值时沿 list[0] 找；都没有就保留空值原样返回。 | index.ts:533-543 | volatile-config.spec.ts；loader-config-diff.spec.ts | K10 | `schema::resolve` 的第 3 步；默认值存 `SchemaMeta.default: Option<Value>`；「空」是 `Value::Null`（Rust 没有 undefined；缺键与 null 的区别靠 object 解析的「键在不在」判定，S5） |
| S2 | 校验失败报错 | 路径前缀 $ 起头，字段 .key、索引 [i]、符号 [Symbol()]；消息主体如 expected array but got ...。 | index.ts:218-234 | cordis-config-access.spec.ts（4 条） | K10 | `ValidationError{issues: Vec<Issue{message,path}>}`；路径元素 `Key(String) / Index(usize)`；`Display` 拼 `$.` / `[i]`；字典键路径用 `[<key>]` 替代 symbol 形态（Rust 没有 Symbol） |
| S3 | loose | schema 级开关：解析器抛错时返回 meta.default 而不是抛。 | index.ts:548-553 | loader-config-diff.spec.ts | L1 | `SchemaMeta.loose`；`resolve` 第 5 步的兜底；loose 是**节点级**，不继承 |
| S4 | autofix | 只在调用方传 autofix 时生效：属性解析失败就删掉该键、用默认值顶上（volatile 字段顶的是引用）。 | index.ts:758-771 | volatile-config.spec.ts | K11 / L3 | `ResolveOptions.autofix`；只在 object / array 的属性位置生效；volatile 字段补的是一个**新 `Volatile` 引用**（包默认值），不是普通值 |
| S5 | 未知字段保留 | object 非 strict 时把 schema 没声明的键并回结果；tuple 多出来的元素保留。 | index.ts:805-823、797-803 | cordis-loader-rc9.spec.ts | L1 / L2 | object 解析产出「声明键在前 + 未声明键按输入序」；未声明值存 `ConfigValue`（§6.7）；tuple 尾部多余元素原样保留 |
| S6 | 字典键解析 | dict 的键也过一遍 sKey 校验；strict 时跳过非法键，否则抛。 | index.ts:779-795 | — | L2 | `SchemaNode::Dict{inner,key}`；键解析走同一个 `resolve`（path 段 `<key>`）；strict 来源 = `ResolveOptions.strict` |
| S7 | union | 按 list 顺序试，第一个成功的返回；全失败抛 expected <A\|B> but got <json>，各分支错误收进 messages。 | index.ts:825-835 | — | K10 | 顺序试、首个成功即返；全失败抛 `expected <A\|B> but got <json>`；各分支错误**只进内部诊断**（debug 日志），不进 issues（对齐 dsh 不暴露 messages） |
| S8 | intersect | 每项按 strict 解析；对象 merge、标量不等报错；非 strict 时把输入里的额外键并回来。 | index.ts:837-855 | — | K10 | 各支强制 `strict=true`；object merge 是「先到先得」（已有键不被后支覆盖）；标量不等报错；非 strict 时把输入额外键并回结果 |
| S9 | transform | 先 strict 解析内层；preserve 为真只回调结果，否则同时回调「结果」和「适配后值」——后者才是回写形状。 | index.ts:857-873 | loader-volatile-update.spec.ts | L12 | `SchemaNode::Transform{inner, callback, preserve}`；callback 是 `Rc<dyn Fn(&Value) -> Result<Value, ValidationError>>`；**回写形状** = 解析产出里「可序列化值」那一份（`ordinary` 的另一路），不参与 volatile 比较 |
| S10 | simplify（回写形状） | volatile 先 .get() 解引用；与默认值 deepEqual 返回 null（等于默认的字段不落盘）；object/dict 递归且丢空值；array/tuple 逐项；intersect 各支合并；union 取第一个能解析的分支递归。 | index.ts:422-458 | loader-volatile-update.spec.ts | L12 | `schema::simplify(schema, value) -> Option<Value>`（`None` 表示不落盘，**不用 null 哨兵**，D-M2-06）；volatile 节点先取快照值再按普通字段简化；dict 的默认比较用「缺键等价于 null」的口径（对齐 dsh 的 non-strict deepEqual） |
| S11 | volatile 标记与路径约束 | volatile() 只能包一层（重复包抛 TypeError）；解析时先剥标志解析、成功再包成引用；validateVolatileSchema 要求 volatile 字段在固定对象路径上——祖先 volatile、union/tuple 成员、数组（*）、字典值（*）、字典键（<key>）下都不许再出现 volatile。 | index.ts:480-483、521-530、488-509 | volatile-config.spec.ts（10 条） | K11 | `Volatile<T>` 类型（`T: Clone+Serialize+DeserializeOwned`）；重复包在类型层写不出（`Volatile<Volatile<T>>` 编译不过），运行期仍由 `validate_volatile_schema` 兜底；路径约束逐条照搬（报错文案照抄）；包不上时按 `ValidationError`（S11 的 TypeError 对应）报 |
| S12 | schema 级 lazy | type:'lazy' 解析时走 schema.inner（延迟构造）；volatile 路径校验对 lazy 有例外，只有内层带 kSchema 才深入。 | index.ts:640-647、501 | — | K10（与「惰性配置解析」不是一回事，别混） | `SchemaNode::Lazy{build, cell: OnceCell}`；首次解析时构造并补一次 volatile 路径校验；Rust 的「惰性配置解析」（K10）是 fiber 层的行为，两者不要混称 |

**待补（施工时补齐，就地加行）——v0.2 的处置**

| # | 待补项 | v0.2 处置 |
| --- | --- | --- |
| S13 | 错误消息全文（S2 只记了路径格式） | 施工时补齐：把 `resolve` 每个失败点的消息逐条抄进表（含 `expected … but got …` / `missing required value` / `expected <A\|B> …` / `volatile fields require …`）；**另加一行记「与 JS 的差异」**：值打印用 serde_json（数字 / 转义口径不同，§6.1） |
| S14 | 内建类型取舍：date / regexp / buffer / bitset / natural / percent / function / is | **已定（§6.1）**：不做。理由：这些是 JS 值形态与表单角色的糖；配置值只来自 YAML / JSON；需要时用 `Transform` 或手写 `Schema` |
| S15 | `Schema.extend` 自定义类型支不支持 | **已定（§6.1）**：不支持；自定义类型走 `impl Schema`（编译期，无全局可变状态） |
| S16 | 元数据字段去留：hidden / collapse / role / description / deprecated / experimental / i18n / pattern / link / comment | **已定（§6.1）**：保留 default/required/volatile/loose/min/max/step/pattern/description/link/comment/hidden/deprecated/experimental/role；不做 i18n / collapse / extra / badges（M2 与 M3 都没有消费者） |
| S17 | 开关交互矩阵：loose × autofix × required × 默认值 | **已定口径（§6.1 的矩阵表）**；施工时按矩阵逐格补一行行为断言（对应 S-SCH-06） |
| S18 | 与选项校验的合并口径：`validateOptions` 的 EntryValidationError / formatIssues / formatLocation（L1）与本表的 ValidationError 是两套形状 | **已定口径（§7.3 的表）**；施工时把「两套形状不合并」的理由与两条用例（S-SCH-02 / S-LD-01）补进行 |
| S19 | strict 的触发面：谁传、什么时候为真 | **已定口径（§6.1）**：resolve 入口参数默认 false；intersect / transform.inner 强制 true；dict / tuple 的 strict 只决定「跳过还是抛 / 保留多余元素」；无 schema 级 strict 开关。施工时逐条补行 |

**v0.2 新增的 Rust 侧行（不是 dsh 语义，是本实现的约束）**

| # | 语义 | 说明 | 来源 | 挂到哪条 |
| --- | --- | --- | --- | --- |
| S20 | `Volatile<T>` 的约束 | `T: Clone + Serialize + DeserializeOwned + 'static`；快照 `Rc<T>` 不可变；只能由内核经 `VolatileHandle::assign` 换；等值按序列化后的 JSON 值比较（D-M2-05） | 本方案 §6.2 | K11 |
| S21 | `ConfigValue` 的共享语义 | `Rc` 共享保留 alias 身份；整数 / 浮点分开存（`1` 与 `1.0` 不互变，与 JS 的 number 不同）；到 schema / 插件的边界显式转 `serde_json::Value` | 本方案 §6.7 | L8、L12 |
| S22 | `simplify` 的「不落盘」表达 | `Option<Value>::None` 表示不写进文件（不是 null）；写回层据此删键 | 本方案 §6.2、D-M2-06 | L12 |
