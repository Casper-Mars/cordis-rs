#!/usr/bin/env bash
# AC-09 / W-M4-09 判据脚本：内核零特化
#
# 取数比对一律用 here-string（`grep -qx … <<< "$var"`），不用 `printf … | grep -q`：脚本头是
# set -uo pipefail，grep 命中提前退出会把 printf 打成 SIGPIPE、把「名字存在」误判成不存在
# （P1-02 / T8 顺手收的同型管道，语义 / 输出不变）。
# AC-09 / W-M4-09 判据脚本：内核零特化（「移掉 wasm 后端后，内核与既有测试仍绿」）
# bash scripts/check-ac09-kernel-zero-specialization.sh
#
# 判据（方案 3.1 的第三条退出条件 / 9.1 / 9.4）：
#   1. 原 workspace 里：cargo tree -p cordis-core 与 cargo tree -p cordis-loader（含
#      [dev-dependencies]，-e normal,dev）的依赖树里**没有 wasmtime、没有 cordis-wasm**；
#   2. 把 crates/cordis-wasm 整个移掉之后（临时副本：删掉成员目录、把 cordis-runtime 的
#      wasm feature 与它的 cordis-wasm 可选依赖边去掉 —— 即「关掉动态后端」的最彻底形态，
#      9.4 的「整个方向」那一层），cargo test -p cordis-core -p cordis-loader 仍然通过：
#      内核与装载层的构建与既有测试**不依赖任何 cordis-wasm 成员参与**；
#      M5 / T3 起临时副本**同时移掉宿主 rscordis**（连同它的 workspace 成员行）：rscordis 是宿主、
#      path 依赖 cordis-wasm，只删 wasm 会让临时副本的 workspace 解析失败（cargo 读不到
#      crates/cordis-wasm/Cargo.toml）—— 判据 2 只看 core / loader，宿主随后端一起移出不影响判据；
#   3. 脚本可复跑（幂等：临时副本放 mktemp -d，退出时清掉；不写仓库、不改 Cargo.lock）。
#      副本的 Cargo.lock 由**一条显式的不带 --locked 的 cargo tree** 刷新；之后副本里的 tree / test
#      全部带 --locked（不依赖隐式顺序）。
#
# 只依赖 bash + sed + grep + mktemp + cargo；不需要 python / jq。
# 用法：bash scripts/check-ac09-kernel-zero-specialization.sh（容器 / CI 的 lint job 都直接跑）。
#       cargo 用 CARGO（缺省 cargo）；临时副本用独立的 target 目录（$work/target，可用
#       CARGO_AC09_TARGET_DIR 覆盖），不与被测仓库的 CARGO_TARGET_DIR 混用。
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1

CARGO_BIN="${CARGO:-cargo}"
pass=0
fail=0
ok() { printf 'PASS %s\n' "$1"; pass=$((pass + 1)); }
ng() { printf 'FAIL %s\n' "$1"; fail=$((fail + 1)); }

# --- 判据 1：原 workspace 的 cordis-core / cordis-loader 依赖树里没有 wasmtime 与 cordis-wasm ---
for crate in cordis-core cordis-loader; do
  if ! tree=$("$CARGO_BIN" tree -p "$crate" -e normal,dev --prefix none --locked 2>&1); then
    printf '%s\n' "$tree" | tail -5 >&2
    ng "$crate：cargo tree -p $crate -e normal,dev 失败（断言不空转）"
    continue
  fi
  hits=$(printf '%s\n' "$tree" | grep -E '^(wasmtime|cordis-wasm) ' || true)
  if [ -n "$hits" ]; then
    ng "$crate 的依赖树（含开发依赖）里出现 wasmtime / cordis-wasm：$(printf '%s' "$hits" | tr '\n' ' ')"
  else
    ok "$crate 的依赖树（-e normal,dev）里没有 wasmtime、没有 cordis-wasm"
  fi
done

# --- 判据 2：移掉 cordis-wasm 之后，cordis-core / cordis-loader 的构建与测试仍绿 ---
work=$(mktemp -d "${TMPDIR:-/tmp}/cordis-ac09-XXXXXX") || {
  echo 'FAIL 建不了临时目录（判据 2 不做会空过）'
  exit 1
}
cleanup() { rm -rf "$work"; }
trap cleanup EXIT

mkdir -p "$work/crates"
cp Cargo.toml Cargo.lock rust-toolchain.toml "$work/"
# 移出临时副本的成员：cordis-wasm（后端本体）与 rscordis（宿主 —— M5 / T3 起它 path 依赖 cordis-wasm，
# 只删 wasm 会让临时 workspace 解析失败；判据 2 只看 core / loader 能不能在无 wasm 后端时编译与测试）。
for dir in crates/*; do
  name=$(basename "$dir")
  case "$name" in
    cordis-wasm|rscordis) continue ;;
  esac
  mkdir -p "$work/crates/$name"
  cp -R "$dir/." "$work/crates/$name/"
  rm -rf "$work/crates/$name/target"
done

# 根 workspace：去掉 cordis-wasm 与 rscordis 两个成员。
sed -i '/"crates\/cordis-wasm",/d' "$work/Cargo.toml"
sed -i '/"crates\/rscordis",/d' "$work/Cargo.toml"
# cordis-runtime：去掉 wasm feature、cordis-wasm 可选依赖边与 wasm_host 示例的 required-features 声明
#（示例源码与 wasm_smoke 测试一并删掉 —— 移掉后端之后本来就不该有「wasm 示例」这个构建面）。
sed -i '/^wasm = \["dep:cordis-wasm"\]/d' "$work/crates/cordis-runtime/Cargo.toml"
sed -i '/^cordis-wasm = /d' "$work/crates/cordis-runtime/Cargo.toml"
sed -i '/^#.*cordis-wasm/d' "$work/crates/cordis-runtime/Cargo.toml"
sed -i '/^\[\[example\]\]$/,/^required-features = \["wasm", "std-fs"\]$/d' "$work/crates/cordis-runtime/Cargo.toml"
rm -f "$work/crates/cordis-runtime/examples/wasm_host.rs"
rm -f "$work/crates/cordis-runtime/tests/wasm_smoke.rs"

if [ -d "$work/crates/cordis-wasm" ] || [ -d "$work/crates/rscordis" ]; then
  ng "临时副本里 cordis-wasm / rscordis 还在（没有真的移除，判据 2 不算数）"
elif grep -q 'cordis-wasm' "$work/Cargo.toml" "$work/crates/cordis-runtime/Cargo.toml" \
  || grep -q 'rscordis' "$work/Cargo.toml"; then
  ng "临时副本里还留着 cordis-wasm / rscordis 的成员或依赖声明（移除不彻底，判据 2 不算数）"
else
  ok "临时副本已移掉 cordis-wasm（成员目录 + runtime 的 wasm feature / 可选依赖 / 示例面）与宿主 rscordis（path 依赖 cordis-wasm，随后端一起移出）"
fi

# 临时副本用**独立的 target 目录**（缺省 $work/target；可用 CARGO_AC09_TARGET_DIR 覆盖）：
# 不与被测仓库的 CARGO_TARGET_DIR 混用 —— 两份 workspace 的 path crate 构件会撞同名 unit 目录，
# 上一次构建被中断留下的空构件会让下一次测试假失败；独立目录退出即清（trap），也不写仓库。
AC09_TARGET="${CARGO_AC09_TARGET_DIR:-$work/target}"

# **显式刷新临时副本的 Cargo.lock**（不依赖隐式顺序）：去掉 cordis-wasm 成员与 runtime 的 wasm
# feature 之后，lock 要裁掉 cordis-wasm / wasmtime 等条目 —— 这一步**故意不带 --locked**（它就是
# 负责重写副本 lock 的那一步）；之后的 tree 与 test 全部带 --locked，不再依赖「前一条 tree 顺手
# 改了 lock」。**别给这一步补 --locked**：那会因为副本 lock 还是旧 workspace 的形状而失败（误报），
# 而不是判据 2 真红。
if ! (cd "$work" && "$CARGO_BIN" tree -p cordis-core -e normal,dev --prefix none >/dev/null 2>"$work/ac09-lock.log"); then
  tail -10 "$work/ac09-lock.log" >&2
  ng "临时副本的 Cargo.lock 刷新失败（后面的 --locked 步骤会随之失败）"
else
  ok "临时副本的 Cargo.lock 已按移除后的成员表刷新（显式一步；之后的 tree / test 全部 --locked）"
fi

# 临时副本里再确认一次：core / loader 的依赖树没有 wasmtime / cordis-wasm（--locked：lock 已刷新）。
core_tree_ok=1
for crate in cordis-core cordis-loader; do
  if ! tree=$(cd "$work" && "$CARGO_BIN" tree -p "$crate" -e normal,dev --prefix none --locked 2>&1); then
    printf '%s\n' "$tree" | tail -5 >&2
    ng "临时副本：cargo tree -p $crate --locked 失败"
    core_tree_ok=0
    continue
  fi
  if grep -qE '^(wasmtime|cordis-wasm) ' <<< "$tree"; then
    ng "临时副本：$crate 的依赖树里仍有 wasmtime / cordis-wasm"
    core_tree_ok=0
  fi
done
if [ "$core_tree_ok" -eq 1 ]; then
  ok "临时副本（无 cordis-wasm）里 cordis-core / cordis-loader 的依赖树也没有 wasmtime"
fi
if (cd "$work" && CARGO_TARGET_DIR="$AC09_TARGET" "$CARGO_BIN" test -p cordis-core -p cordis-loader --locked >"$work/ac09-test.log" 2>&1); then
  summary=$(grep -E '^test result:' "$work/ac09-test.log" | awk '{ ok += $4; failed += $6 } END { printf "ok=%d failed=%d", ok, failed }')
  report_lines=$(grep -cE '^test result:' "$work/ac09-test.log" || true)
  ok "移掉 cordis-wasm 之后 cargo test -p cordis-core -p cordis-loader 通过（$report_lines 个 test result 行，$summary）"
else
  tail -30 "$work/ac09-test.log" >&2
  ng "移掉 cordis-wasm 之后 cargo test -p cordis-core -p cordis-loader 失败（内核不再零特化）"
fi

echo
echo "# 结果：PASS $pass / FAIL $fail"
if [ "$fail" -ne 0 ]; then
  echo "check-ac09-kernel-zero-specialization 失败：$fail 项"
  exit 1
fi
echo 'check-ac09-kernel-zero-specialization 通过'
exit 0
