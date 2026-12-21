# 给人用的 Makefile：agent 直接跑 cargo（项目开发容器里没有 make，也不需要它）。
#
#   make lint-wiki   wiki 自检（与仓库原有门一致）
#   make check-deps  依赖边界门：§5.2 三条 tree + M3 的插件包 tree 四条（共八条断言：core / core-macros /
#                    loader / cordis-plugin-logger-console / cordis-plugin-timer 的正常依赖无 tokio 与 fs crate；
#                    cordis-plugin-group / cordis-plugin-include 薄壳只到 cordis-loader，且 loader 不反向依赖）
#                    + §9.1 的 std::fs / std::process / std::net 只在 runtime
#   make build / test / fmt / fmt-check / clippy / doc
#   make lint        静态门合集：wiki + rustfmt + clippy + doc
#   make ci          lint + check-deps 之后再 build + test（与 .github/workflows/ci.yml 同序）
#
# 有 cargo 的环境都能用（工具链版本由 rust-toolchain.toml 固定）。要换 cargo 可覆盖 CARGO。
CARGO ?= cargo

.PHONY: build test fmt fmt-check clippy doc lint ci lint-wiki check-deps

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

## check-deps: 依赖边界断言（§5.2 三条 tree + M3 的 plugin tree 两条（logger-console / timer）+ §9.1 的 std::fs/std::process/std::net grep 一条）
check-deps:
	bash scripts/check-deps.sh

## lint: 静态门合集（wiki + rustfmt + clippy + doc）
lint: lint-wiki fmt-check clippy doc

## ci: 与 CI workflow 同序（lint + check-deps 之后再 build + test）
ci: lint check-deps build test
