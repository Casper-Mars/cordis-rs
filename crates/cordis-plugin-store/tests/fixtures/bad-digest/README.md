# 夹具：bad-digest（改载荷摘要的坏包）

M5 / T1 建，供后续卡（T4 的 `tests/verify.rs` / M5-AC04「载荷摘要不符」）复用。

| 文件 | 是什么 |
| --- | --- |
| `component.wasm` | 未打包的 hello 组件（与 `crates/cordis-wasm/tests/fixtures/hello/hello.wasm` 逐字节相同） |
| `manifest.yaml` | 嵌进包里的清单（UTF-8 字节）：hello 的清单 + 一个**故意写错**的 `digest` |
| `hello.wasm` | 单个 component 包 = `component.wasm` + 末尾纯追加的 `cordis.manifest` 自定义段（payload = `manifest.yaml` 的字节） |

## 怎么判它是「摘要不符」

- 载荷摘要 = `sha256(去掉 cordis.manifest 段后其余字节)` = `sha256(component.wasm)` =
  `sha256:7c83059e02bf2c49ef26737fabedca6f569eccdfa59dbf8b392ab317f9158ca8`；
- 清单声明的 `digest` = `sha256:6f2952e26a2038b62ac86eca1b1737b67a9f6627708df96437fdf2157333a292`
  （`sha256("cordis-plugin-store bad-digest fixture (not the payload)")`，格式合法但与载荷不符）；
- 所以安装期「`sha256(载荷) == 清单 digest`」不过 → `plugin.digest_mismatch`（退出码 4，
  消息带期望值 + 实际值 + 来源）。

## 怎么复用

- **单文件 / 包路径**：直接读 `hello.wasm`，走包读取（`Package::read`）→ 拿 `manifest_text()` 与
  `digest()` 比对，不符即拒。
- **目录形态**：把 `component.wasm` 当组件、`manifest.yaml` 当清单（`add <目录>` 的形态），
  「清单声明了 digest 但与实算不符」同一条规则。
- 逐字节相等断言：`embed_manifest(component.wasm, manifest.yaml)` 的产物就是 `hello.wasm`
  （`crates/cordis-plugin-store/tests/package.rs` 的 `bad_digest_fixture_uses_the_same_rule_…` 钉着）。

## 怎么造的

`node` 按 wasm 二进制段帧格式手工追加：`[0] + LEB(section 内容长度) + LEB(名字长度) + "cordis.manifest" +
manifest.yaml 的 UTF-8 字节`（与 `wasm-encoder` 的 `CustomSection` 同形）。清单的 `digest` 字段在嵌入
之前就写好（发布流程里 embed 是最后一步）。
