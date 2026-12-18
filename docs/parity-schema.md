# Schema 语义对照账本（cordis-rs · M2）

> 状态：**起头版 v0.1**（2026-12-18）。这是 [parity.md](parity.md) §6 开放问题 O5 那块空白的起头，M2 施工时边做边补。
> 上游基线：deepseek-harness `d87fa15ef2c744cab21b4684eb7bd3d882c36a39`（`vendor/schemastery/src/index.ts` 962 行；`vendor/README.md` 的 P7 / P8）。
> 下表的行号一律指这个基线的 `vendor/schemastery/src/index.ts`。
> 本页只登记「语义」，不写实现；「Rust 落法」由 M2 技术方案定，v0.1 只记已知约束。

## 0 怎么用

- 每行一条语义：dsh 行为 → 来源符号 → 参照用例 → 挂到 M2 哪条 parity 条目。
- 覆盖判据：[parity.md](parity.md) 的 K10 / K11 / L1 / L3 / L12 五条里出现的 schema 语义，都要在本页有一行；缺行就是缺验收。
- 补法：M2 施工时发现新的语义差异，就地加一行并写日期；不另开文件、不改 [parity.md](parity.md) 里那五条的处置。

## 1 已确认语义（源码与用例都指得到）

| # | 语义 | dsh 行为（要点） | 来源 | 参照用例 | 挂到哪条 |
|---|---|---|---|---|---|
| S1 | 默认值填充 | 输入为空时：`required` 抛 `missing required value`；否则取 `meta.default` 克隆后继续解析；`intersect` 自身没默认值时沿 `list[0]` 找；都没有就保留空值原样返回。 | index.ts:533-543 | volatile-config.spec.ts；loader-config-diff.spec.ts | K10 |
| S2 | 校验失败报错 | 路径前缀 `$` 起头，字段 `.key`、索引 `[i]`、符号 `[Symbol()]`；消息主体如 `expected array but got ...`。 | index.ts:218-234 | cordis-config-access.spec.ts（4 条） | K10 |
| S3 | `loose` | schema 级开关：解析器抛错时返回 `meta.default` 而不是抛。 | index.ts:548-553 | loader-config-diff.spec.ts | L1 |
| S4 | `autofix` | 只在调用方传 `autofix` 时生效：属性解析失败就删掉该键、用默认值顶上（volatile 字段顶的是引用）。 | index.ts:758-771 | volatile-config.spec.ts | K11 / L3 |
| S5 | 未知字段保留 | `object` 在非 strict 时把 schema 没声明的键原样并回结果；`tuple` 多出来的元素保留。 | index.ts:805-823、797-803 | cordis-loader-rc9.spec.ts | L1 / L2（entry 未知字段保留） |
| S6 | 字典键解析 | `dict` 的键也过一遍 `sKey` 校验；strict 时跳过非法键，否则抛。 | index.ts:779-795 | — | L2 |
| S7 | `union` | 按 `list` 顺序试，第一个成功的返回；全失败抛 `expected <A|B> but got <json>`，各分支的错误收进 messages。 | index.ts:825-835 | — | K10 |
| S8 | `intersect` | 每项按 strict 解析；对象 merge、标量不等就报错；非 strict 时把输入里的额外键并回来。 | index.ts:837-855 | — | K10 |
| S9 | `transform` | 先 strict 解析内层；`preserve` 为真只回调结果，否则同时回调「结果」和「适配后值」——后者才是回写形状。 | index.ts:857-873 | loader-volatile-update.spec.ts（回写形状） | L12 |
| S10 | `simplify`（回写形状） | volatile 先 `.get()` 解引用；与默认值 deepEqual 就返回 null（等于默认的字段不落盘）；object / dict 递归且丢掉空值；array / tuple 逐项；intersect 各支合并；union 取第一个能解析的分支递归。 | index.ts:422-458 | loader-volatile-update.spec.ts「reloads real YAML and persists plain values…」 | L12 |
| S11 | volatile 标记与路径约束 | `volatile()` 只能包一层（重复包抛 TypeError）；解析时先剥掉标志解析、成功再把值包成引用；`validateVolatileSchema` 要求 volatile 字段必须在固定对象路径上——祖先 volatile、union / tuple 成员、数组（`*`）、字典值（`*`）、字典键（`<key>`）下都不允许再出现 volatile。 | index.ts:480-483、521-530、488-509 | volatile-config.spec.ts（10 条） | K11 |
| S12 | schema 级 `lazy` | `type:'lazy'` 解析时走 `schema.inner`（延迟构造）；volatile 路径校验对 lazy 有例外，只有内层带 `kSchema` 才深入。 | index.ts:640-647、501 | — | K10（注意：这不是「惰性配置解析」，两条别混） |

## 2 待补（起头时留白，M2 施工时填）

- **S13 错误消息全文**：S2 只记了路径格式，各类消息的文案（`expected string but got ...`、`missing required value`、volatile 路径那条）要逐条抄一遍，才知道 Rust 侧的错误类型要带哪些字段。
- **S14 内建类型取舍**：`date` / `regexp` / `buffer` / `bitset` / `natural` / `percent` / `function` / `is` 这些类型 Rust 侧要不要有？不是照抄，要在方案里逐条给处置（对齐 parity §1.1 的四类处置）。
- **S15 `Schema.extend` 自定义类型**：dsh 靠它注册新类型；Rust 侧是否支持（倾向不支持，理由写进方案），以及不支持之后 loader 的行为差异。
- **S16 元数据字段的去留**：`hidden` / `collapse` / `role` / `description` / `deprecated` / `experimental` / `i18n` / `pattern` / `link` / `comment` 哪些只影响界面展示（不带）、哪些影响 loader 行为（要带）。
- **S17 开关交互矩阵**：`loose` × `autofix` × `required` × 默认值，四者组合行为要穷举一遍——S3 / S4 只各记了一半。
- **S18 与选项校验的合并口径**：`validateOptions` 的 `EntryValidationError` / `formatIssues` / `formatLocation`（L1）和这里的 `ValidationError` 是两套错误形状，合并成哪一套要在方案里定。
- **S19 `strict` 模式的触发面**：`strict` 由谁传、什么时候为真（`transform` / `intersect` / `union` 内部会传），Rust 侧对应什么参数。

## 3 复现与证据

- 上游源码：deepseek-harness，基线 commit `d87fa15ef2c744cab21b4684eb7bd3d882c36a39`（`vendor/schemastery/src/index.ts`）。
- 本页 12 条已确认语义都是读源码得出的（静态分析）；**未执行任何上游测试**——参照用例只用来指明「这条语义在 dsh 那边被哪些 spec 断言」，具体用例数见 [parity.md](parity.md) §8 的测试来源表。
- 与 [parity.md](parity.md) 的分工：parity 管「这条能力怎么处置（必须 / 可改形态 / 不适用 / 不要）」；本页只管「配置 schema 的逐条语义」，处置仍以 parity 为准。

## 4 变更记录

- 2026-12-18：v0.1 起头。12 条已确认语义 + 7 条待补；上游基线 `d87fa15e`；负责人同日定「起头 + 边做边补」（issue #3 的交付物里登记本页）。
