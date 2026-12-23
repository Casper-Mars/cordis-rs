#!/usr/bin/env bash
# 构建 guest 组件并落成 fixture（方案 §9.2 第 3 条）：bash scripts/build-guest-fixtures.sh [输出根目录]
#
# 从 guest/ 这个**独立 workspace**（不在宿主 workspace 里）按 wasm32-wasip2 编出组件，连同各自的
# manifest.yaml 落成 <输出根>/ 下的「插件目录」：hello / fail-configure / early-dispose（M4 / T4）、
# greeter-provider / greeter-consumer / timer-guest（M4 / T5 的类型化服务与定时器）、
# dyn-definition / dyn-provider / dyn-consumer / dyn-provider-alt / dyn-consumer-alt / dyn-alpha
# 与 dyn-value-provider / dyn-value-consumer（M4 / T6 的动态服务桥，后者是复合 Val 的夹具）与
# event-guest / event-listener（M4 / T7 的事件双向桥）、fail-guest（M4 / T8 的四类失败夹具）与
# reload-provider / reload-trap（M4 / T9 的热换新版 0.2.0 与激活失败版 0.3.0）：
#
#   - 默认输出根 = crates/cordis-wasm/tests/fixtures（**提交进仓库**的最小组件；cargo test --workspace
#     在没装 wasm target、没有 guest 产物的机器上也读得到，见 crates/cordis-wasm/build.rs）；
#   - CI 传一个临时目录（\$RUNNER_TEMP/wasm-fixtures），再用 CORDIS_WASM_FIXTURE_DIR 指过去 —— 那时
#     cordis-wasm 的集成用例跑的是**刚构建出来的产物**，不依赖提交的二进制是否与源码同步；
#   - 顺带把 hello.wasm 放到 guest/hello/（.gitignore 的）：examples/wasm_host 的「-- guest/hello」直接跑。
#
# 前置：rustup target add wasm32-wasip2。
# 用法（容器里的形态）：CARGO_TARGET_DIR=/target/guest bash scripts/build-guest-fixtures.sh
set -euo pipefail
cd "$(dirname "$0")/.." || exit 1

out_root="${1:-crates/cordis-wasm/tests/fixtures}"
target_dir="${CARGO_TARGET_DIR:-guest/target}"
case "$target_dir" in
  /*) ;;
  *) target_dir="$PWD/$target_dir" ;;
esac
out_dir="$target_dir/wasm32-wasip2/release"

# **按字节可复现（M4 / T8 第 3 轮评审 minor 5）**：生成的胶水文件路径
# （`${OUT_DIR}/cordis_plugin_glue.rs`，由 `export_plugin!` 的 `include!` 编进来）会留在组件里
# （panic 位置 / `file!()`），实测这是组件里**唯一**一条绝对路径 —— 换一个 `CARGO_TARGET_DIR` 字节就变。
# 这里把构建目录前缀重映射成固定串，于是「同一份 guest 源码 + 同一份 `guest/Cargo.lock` + 同一份
# `rust-toolchain.toml`」在任何 target 目录下都逐字节一致（两次干净重编的 sha256 记在
# `docs/test-baseline.md` §4.16 的「夹具可复现」段）。
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=${target_dir}=/cordis-guest-build"

echo "==> building guest workspace for wasm32-wasip2 (release)"
(cd guest && cargo build --release --target wasm32-wasip2)

mkdir -p "$out_root/hello" "$out_root/fail-configure" "$out_root/early-dispose" \
  "$out_root/greeter-provider" "$out_root/greeter-consumer" "$out_root/timer-guest" \
  "$out_root/dyn-definition" "$out_root/dyn-provider" "$out_root/dyn-consumer" \
  "$out_root/dyn-provider-alt" "$out_root/dyn-consumer-alt" "$out_root/dyn-alpha" \
  "$out_root/dyn-value-provider" "$out_root/dyn-value-consumer" \
  "$out_root/event-guest" "$out_root/event-listener" "$out_root/fail-guest" \
  "$out_root/reload-provider" "$out_root/reload-trap"

cp "$out_dir/hello.wasm" "$out_root/hello/hello.wasm"
cp guest/hello/manifest.yaml "$out_root/hello/manifest.yaml"
cp "$out_dir/fail_configure.wasm" "$out_root/fail-configure/fail_configure.wasm"
cp guest/fail_configure/manifest.yaml "$out_root/fail-configure/manifest.yaml"
cp "$out_dir/early_dispose.wasm" "$out_root/early-dispose/early_dispose.wasm"
cp guest/early_dispose/manifest.yaml "$out_root/early-dispose/manifest.yaml"
cp "$out_dir/greeter_provider.wasm" "$out_root/greeter-provider/greeter_provider.wasm"
cp guest/greeter_provider/manifest.yaml "$out_root/greeter-provider/manifest.yaml"
cp "$out_dir/greeter_consumer.wasm" "$out_root/greeter-consumer/greeter_consumer.wasm"
cp guest/greeter_consumer/manifest.yaml "$out_root/greeter-consumer/manifest.yaml"
cp "$out_dir/timer_guest.wasm" "$out_root/timer-guest/timer_guest.wasm"
cp guest/timer_guest/manifest.yaml "$out_root/timer-guest/manifest.yaml"
# M4 / T6：动态服务桥的 A / B / C 与类型比对对照（宿主绑定表里没有 cordis:plugin-dyn 的接口）。
cp "$out_dir/dyn_definition.wasm" "$out_root/dyn-definition/dyn_definition.wasm"
cp guest/dyn_definition/manifest.yaml "$out_root/dyn-definition/manifest.yaml"
cp "$out_dir/dyn_provider.wasm" "$out_root/dyn-provider/dyn_provider.wasm"
cp guest/dyn_provider/manifest.yaml "$out_root/dyn-provider/manifest.yaml"
cp "$out_dir/dyn_consumer.wasm" "$out_root/dyn-consumer/dyn_consumer.wasm"
cp guest/dyn_consumer/manifest.yaml "$out_root/dyn-consumer/manifest.yaml"
cp "$out_dir/dyn_provider_alt.wasm" "$out_root/dyn-provider-alt/dyn_provider_alt.wasm"
cp guest/dyn_provider_alt/manifest.yaml "$out_root/dyn-provider-alt/manifest.yaml"
cp "$out_dir/dyn_consumer_alt.wasm" "$out_root/dyn-consumer-alt/dyn_consumer_alt.wasm"
cp guest/dyn_consumer_alt/manifest.yaml "$out_root/dyn-consumer-alt/manifest.yaml"
cp "$out_dir/dyn_alpha.wasm" "$out_root/dyn-alpha/dyn_alpha.wasm"
cp guest/dyn_alpha/manifest.yaml "$out_root/dyn-alpha/manifest.yaml"
# 评审 minor 6：复合 Val（record / list / option / variant / tuple）的提供方 / 消费方。
cp "$out_dir/dyn_value_provider.wasm" "$out_root/dyn-value-provider/dyn_value_provider.wasm"
cp guest/dyn_value_provider/manifest.yaml "$out_root/dyn-value-provider/manifest.yaml"
cp "$out_dir/dyn_value_consumer.wasm" "$out_root/dyn-value-consumer/dyn_value_consumer.wasm"
cp guest/dyn_value_consumer/manifest.yaml "$out_root/dyn-value-consumer/manifest.yaml"
# M4 / T7：事件双向桥的示例插件（发 / 听）。
cp "$out_dir/event_guest.wasm" "$out_root/event-guest/event_guest.wasm"
cp guest/event_guest/manifest.yaml "$out_root/event-guest/manifest.yaml"
cp "$out_dir/event_listener.wasm" "$out_root/event-listener/event_listener.wasm"
cp guest/event_listener/manifest.yaml "$out_root/event-listener/manifest.yaml"
# M4 / T8：四类失败的夹具（trap / 烧 fuel 与 epoch / 涨内存）。
cp "$out_dir/fail_guest.wasm" "$out_root/fail-guest/fail_guest.wasm"
cp guest/fail_guest/manifest.yaml "$out_root/fail-guest/manifest.yaml"
# M4 / T9：热换的新版（greeter-provider 0.2.0）与激活失败版（greeter-provider 0.3.0，start 里 trap）。
cp "$out_dir/reload_provider.wasm" "$out_root/reload-provider/reload_provider.wasm"
cp guest/reload_provider/manifest.yaml "$out_root/reload-provider/manifest.yaml"
cp "$out_dir/reload_trap.wasm" "$out_root/reload-trap/reload_trap.wasm"
cp guest/reload_trap/manifest.yaml "$out_root/reload-trap/manifest.yaml"

# examples/wasm_host 的插件目录（manifest.yaml 的 entry: hello.wasm 相对清单所在目录）。
cp "$out_dir/hello.wasm" guest/hello/hello.wasm

echo "==> fixtures written to $out_root"
ls -la "$out_root/hello" "$out_root/fail-configure" "$out_root/early-dispose" \
  "$out_root/greeter-provider" "$out_root/greeter-consumer" "$out_root/timer-guest" \
  "$out_root/dyn-definition" "$out_root/dyn-provider" "$out_root/dyn-consumer" \
  "$out_root/dyn-provider-alt" "$out_root/dyn-consumer-alt" "$out_root/dyn-alpha" \
  "$out_root/dyn-value-provider" "$out_root/dyn-value-consumer" \
  "$out_root/event-guest" "$out_root/event-listener" "$out_root/fail-guest" \
  "$out_root/reload-provider" "$out_root/reload-trap" guest/hello/hello.wasm
