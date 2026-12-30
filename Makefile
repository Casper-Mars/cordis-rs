# 给人用的 Makefile：agent 直接跑 cargo（项目开发容器里没有 make，也不需要它）。
#
#   make lint-wiki   wiki 自检（与仓库原有门一致）
#   make check-deps  依赖边界门（脚本实跑 PASS 24 条 = 3 + 8 + 5 + 1 + 1 + 2 + 3 + 1，逐条与 check-deps.sh 的输出一一对应）：
#                    ① core / core-macros / loader 的三条 tree（core / loader 的正常依赖无 tokio 与 fs crate；
#                       macros 只有编译期依赖）= 3
#                    ② 插件包与薄壳 tree 八条（logger-console 1 / timer 1 / group 2 / include 2 / hmr 2：
#                       logger-console / timer 只到 core；group / include 薄壳只到 cordis-loader 且 loader 不反向
#                       依赖；hmr 只到 core / loader / timer / serde_json 且三个下层不反向依赖它）= 8
#                    ③ M5 五条（cordis-plugin-store 正常依赖无 tokio / 异步运行时 / HTTP / fs crate 一条；
#                       它的树（含开发依赖 -e normal,dev）无 tokio / wasmtime / ureq / clap 一条；内核四 crate /
#                       五个插件包 / plugin-store 的树里没有 cordis-plugin-store 一条；同理没有 rscordis 一条；
#                       rscordis 自己的依赖面一条）= 5
#                    ④ §9.2 第 4 条的 ureq 反向断言（只到 rscordis，含开发依赖）= 1
#                    ⑤ §9.1 的 notify 反向断言（T7 / API-32：cargo tree -i notify -e normal,dev 只列出
#                       cordis-runtime —— 连开发依赖一起看）= 1
#                    ⑥ M4 §9.1 的 wasmtime 两条（反向只到 cordis-wasm 以及开了 wasm feature 的 cordis-runtime；
#                       core / loader 的依赖树含开发依赖里 grep 不到 wasmtime）= 2
#                    ⑦ P1 三条（dsh-core 的正向直接依赖面一条（只到 cordis-core + serde / serde_json / zstd）；
#                       它的压缩依赖面只加 zstd 一条；内核四 crate 的树含开发依赖里没有 dsh-core 一条）= 3
#                    ⑧ §9.1 的 std::fs / std::process / std::net 代码面 grep 一条（放行面含 dsh-core 的两处）= 1
#   make check-parity 行为项差集门（docs/parity.md §9 的行为项编号 ↔ crates/ 里的编号用例；本期 40 条编号 / 缺项 0）
#   make check-p1-parity P1 行为项差集门（docs/parity-p1.md §9 的 P1xx-B<n> 编号 ↔ crates/ 里的 p1xx_b<n>_ 前缀用例；本期 P101 组 29 行 / 缺项 0）
#   make check-parity-refs 账本上游引用核对门（docs/parity.md 的 vendor/...#符号 引用 ↔ pin 住的上游快照；
#                    期望条数见脚本顶部常数 EXPECTED_SRC_REFS / EXPECTED_README_REFS /
#                    EXPECTED_PARITY_PATCH_IDS / EXPECTED_UPSTREAM_PATCH_IDS（当前 172 / 32 / 33 / 33，
#                    不符即红）；没有本地快照时按 pin 从上游取（429 / 5xx / 网络错误重试 4 次，退避
#                    2 / 6 / 15 秒；404 不重试、仍按文件缺失判红；取不到上游仍 exit 非 0，判据不放宽），
#                    离线可给 CORDIS_DSH_SNAPSHOT_DIR 指本地快照目录，或给 CORDIS_DSH_SNAPSHOT_CACHE_DIR
#                    指按 pin 缓存的根目录（<root>/<pin> 缓存命中即离线跑，miss 取完写回））
#   make check-wasm-parity M4 的 W 编号差集门（docs/parity.md §10 的 17 行 ↔ crates/ 里的 W-M4 具名用例；缺项 0）
#   make check-ac09  AC-09 / W-M4-09 判据：移掉 cordis-wasm 后 cordis-core / cordis-loader 的构建与测试仍绿
#   make check-p1-02-fixtures P1-02 黄金样本 sha 门（fixtures/p1-02 的 manifest.json ↔ 样本字节 / ts-verdict.json；
#                    样本缺失 / 多出 / sha 不符 / verdict 缺失都红；不需要 cargo，只要 bash + python3）
#   make check-p1-04-fixtures P1-04 黄金样本 sha 门（fixtures/p1-04 的 manifest.json ↔ 57 份样本字节 / ts-verdict.json；
#                    样本缺失 / 多出 / sha 不符 / 后缀与 encoding 不符 / verdict 缺失或没过都红；不需要 cargo / node）
#   make check-test-shards 测试目标覆盖守卫（TABLE_TEST / TABLE_FRESH 目标粒度批次表 <-> workspace 目标清单 <-> ci.yml
#                    矩阵 include 行与 job 结构；漏目标 / 重目标 / 未知目标 / 矩阵被改 / YAML if: 与 continue-on-error /
#                    --no-run --skip --exclude 都判红；依赖 bash 4+ 与 coreutils，PATH 里有 cargo 时再核 cargo metadata；
#                    批次表唯一来源在 scripts/check-test-shards.sh 顶部；本地 `make test` 仍跑全量 cargo test --workspace）
#   make build / test / fmt / fmt-check / clippy / doc
#   make lint        静态门合集：wiki + rustfmt + clippy + doc
#   make ci          与 .github/workflows/ci.yml 里 gates + clippy-fast + clippy-wasm 三个 job 的门同一组：lint（wiki / fmt / clippy / doc）
#                    + check-deps + check-parity + check-p1-parity + check-p1-02-fixtures + check-p1-04-fixtures
#                    + check-parity-refs + check-wasm-parity + check-ac09 + check-test-shards，之后 build + test
#
# 有 cargo 的环境都能用（工具链版本由 rust-toolchain.toml 固定）。要换 cargo 可覆盖 CARGO。
CARGO ?= cargo

.PHONY: build test fmt fmt-check clippy doc lint ci lint-wiki check-deps check-parity check-p1-parity check-p1-02-fixtures check-p1-04-fixtures check-parity-refs check-wasm-parity check-ac09 check-test-shards

## build: 构建 workspace
build:
	$(CARGO) build --workspace

## test: 全部测试（行为基线用例 T-LIFE-* / S-*、签名用例 API-*、doctest）
test:
	$(CARGO) test --workspace

## fmt: 按 rustfmt 默认风格就地格式化（仓库不放 rustfmt.toml）
fmt:
	$(CARGO) fmt --all

## fmt-check: 风格门（不改文件）
fmt-check:
	$(CARGO) fmt --all -- --check

## clippy: lint 门（-D warnings：warning 也算红）
clippy:
	$(CARGO) clippy --workspace --all-targets -- -D warnings

## doc: 文档构建（rustdoc 断链会红）
doc:
	$(CARGO) doc --workspace --no-deps

## lint-wiki: wiki 层自检（目录名小写 / 锚点存活 / index 双向一致）
lint-wiki:
	bash scripts/lint-wiki.sh

## check-deps: 依赖边界断言（脚本实跑 PASS 24 条 = core / core-macros / loader 三条 tree + 插件包与薄壳 tree 八条（logger-console 1 / timer 1 / group 2 / include 2 / hmr 2）+ M5 五条（cordis-plugin-store 正常依赖无 tokio 等一条 / 它的树含开发依赖无 tokio·wasmtime·ureq·clap 一条 / 各树里没有 cordis-plugin-store 一条 / 各树里没有 rscordis 一条 / rscordis 依赖面一条）+ §9.2 第 4 条 ureq 反向断言一条 + §9.1 的 notify 反向断言一条（T7 / API-32：cargo tree -i notify -e normal,dev 只列出 cordis-runtime，含开发依赖）+ M4 §9.1 的 wasmtime 两条（反向只到 cordis-wasm / 开了 wasm feature 的 cordis-runtime；core / loader 的树里没有它）+ P1 三条（dsh-core 的正向直接依赖面只到 cordis-core + serde / serde_json / zstd / 压缩依赖面只加 zstd / 内核四 crate 的树含开发依赖里没有 dsh-core）+ §9.1 的 std::fs·std::process·std::net 代码面 grep 一条 = 24；逐条见 scripts/check-deps.sh 头部与该脚本的输出）
check-deps:
	bash scripts/check-deps.sh

## check-parity: 行为项差集门（docs/parity.md §9 的行为项编号 ↔ crates/ 里的编号用例；差集非空即红；本期 40 条编号 / 38 条有具名用例 / 2 条不适用豁免 / 缺项 0）
check-parity:
	bash scripts/check-parity-items.sh

## check-p1-parity: P1 行为项差集门（docs/parity-p1.md §9 的 P1xx-B<n> 编号 ↔ crates/ 里的 p1xx_b<n>_ 前缀用例；差集非空即红；本期 P101 组 29 行 + P102 组 22 行 = 51 行 / 缺项 0）
check-p1-parity:
	bash scripts/check-p1-parity-items.sh

## check-p1-02-fixtures: P1-02 黄金样本门（fixtures/p1-02/manifest.json 的 sha256 / 字节数 / 后缀 ↔ 样本文件 ↔
## ts-verdict.json 的判官条目；样本缺失 / 多出 / sha 不符 / verdict 缺失都红；不需要 cargo）
check-p1-02-fixtures:
	bash scripts/check-p1-02-fixtures.sh

## check-p1-04-fixtures: P1-04 黄金样本门（fixtures/p1-04/manifest.json 的 sha256 / 字节数 / 后缀 ↔ 四族样本 ↔
## ts-verdict.json 的 TS 判官条目；样本缺失 / 多出 / sha 不符 / verdict 缺失或每份不是 pass 都红；不需要 cargo / node）
check-p1-04-fixtures:
	bash scripts/check-p1-04-fixtures.sh

## check-parity-refs: 账本上游引用核对门（docs/parity.md 的 vendor/...#符号 引用 ↔ pin 住的上游快照：文件存在 + 符号能找到（剥掉注释后段级词法匹配）；§5 补丁 ID ↔ 上游 vendor/README.md 本地修改日志双向对齐；期望条数以脚本顶部常数 EXPECTED_SRC_REFS / EXPECTED_README_REFS / EXPECTED_PARITY_PATCH_IDS / EXPECTED_UPSTREAM_PATCH_IDS 为唯一判据——当前 172 / 32 / 33 / 33，不符即红；pin 取账本头部「上游基线」声明；没有本地快照时按 pin 从上游取（429 / 5xx / 网络错误重试 4 次、退避 2 / 6 / 15 秒，404 不重试仍判文件缺失，取不到上游仍 exit 非 0，判据不放宽），离线可给 CORDIS_DSH_SNAPSHOT_DIR 指本地快照目录，或给 CORDIS_DSH_SNAPSHOT_CACHE_DIR 指按 pin 缓存的根目录——<root>/<pin> 命中即离线跑，miss 取完写回）
check-parity-refs:
	python3 scripts/check-parity-refs.py

## check-wasm-parity: M4 的 W 编号差集门（docs/parity.md §10 的 17 行 ↔ crates/ 里的 W-M4 具名用例；差集非空即红；本期 17 行 / 缺项 0）
check-wasm-parity:
	bash scripts/check-wasm-parity-items.sh

## check-ac09: AC-09 / W-M4-09 判据（移掉 cordis-wasm 后 cordis-core / cordis-loader 的构建与既有测试仍绿；cargo tree 无 wasmtime）
check-ac09:
	bash scripts/check-ac09-kernel-zero-specialization.sh

## check-test-shards: 测试目标覆盖守卫（TABLE_TEST / TABLE_FRESH 目标粒度批次表 <-> workspace 目标清单（lib / doc / 每个 tests/*.rs / bin / example）<-> ci.yml 的矩阵 include 行（逐字相等）与 job 结构；漏目标 / 重目标 / 未知目标 / 矩阵被改 / YAML if: 与 continue-on-error / --no-run --skip --exclude 都判红。批次表唯一来源是 scripts/check-test-shards.sh 顶部；本地 `make test` 仍跑全量 cargo test --workspace）
check-test-shards:
	bash scripts/check-test-shards.sh check

## lint: 静态门合集（wiki + rustfmt + clippy + doc）
lint: lint-wiki fmt-check clippy doc

## ci: 与 .github/workflows/ci.yml 里 gates + clippy-fast + clippy-wasm 三个 job 的门同一组（lint + check-deps + check-parity + check-p1-parity + check-p1-02-fixtures + check-parity-refs + check-wasm-parity + check-ac09 + check-test-shards 之后再 build + test；build / test 仍是全量 workspace）
ci: lint check-deps check-parity check-p1-parity check-p1-02-fixtures check-p1-04-fixtures check-parity-refs check-wasm-parity check-ac09 check-test-shards build test
