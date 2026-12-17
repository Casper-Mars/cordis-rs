.PHONY: lint-wiki lint-fmt lint-clippy lint

# cargo 的调用方式：默认直接调 cargo（在带 toolchain 的环境里跑）。
# agent 容器里没有 toolchain，可以指向项目开发容器：
#   make lint CARGO_RUN='docker exec -e CARGO_TARGET_DIR=/target -w /work/<worktree 相对 repos 的路径> dsh-cordis-rs-dev cargo'
CARGO_RUN ?= cargo

## lint-wiki: wiki 层自检（目录名小写 / 锚点存活 / index 双向一致）
lint-wiki:
	bash scripts/lint-wiki.sh

## lint-fmt: rustfmt 风格检查（rustfmt 默认风格，仓库不放自定义 rustfmt.toml）
lint-fmt:
	$(CARGO_RUN) fmt -p cordis-core -- --check

## lint-clippy: clippy 门（-D warnings：warning 也算红）
lint-clippy:
	$(CARGO_RUN) clippy -p cordis-core --all-targets -- -D warnings

## lint: 静态门合集（wiki + rustfmt + clippy）
lint: lint-wiki lint-fmt lint-clippy
