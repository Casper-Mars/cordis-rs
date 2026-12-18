#!/usr/bin/env bash
# 依赖边界门：bash scripts/check-deps.sh
#
# 覆盖设计里的这几条（不是「全部」）：
#
#   1. §5.2 / §9.1 的 tree 断言之一：cargo tree -p cordis-core -e normal 无 tokio / 异步运行时 /
#      HTTP / fs crate；
#   2. §5.2 / §9.1 的 tree 断言之二：cargo tree -p cordis-loader -e normal 无 tokio / 异步运行时 /
#      HTTP / fs crate；
#   3. §9.1 的代码面断言：std::fs / std::process / std::net 只命中 crates/cordis-runtime/
#      （不变式 6：唯一直接碰文件系统 / 进程的库位置）。
#
# **还没齐的那一条**：§5.2 的第三条 tree 断言（cargo tree -p cordis-core-macros -e normal）——
# cordis-core-macros 尚未进 workspace（由并行的 schema 卡引入），引入它的那张卡在这里补
# `check_tree cordis-core-macros` 一行即可；别把本脚本读成「三条 tree 已齐」。
#
# 第 3 条的匹配与已知盲区：
#   - 匹配 std::fs / std::process / std::net 的任意出现，以及同一行内的花括号写法
#     `use std::{..., fs/process/net, ...}`（benign 的花括号导入如 `use std::{fmt, path::Path}` 不报）。
#   - 盖不住：花括号写法跨行（`use std::{` 与 `fs,` 分行）、经由别名 / 宏 / 生成代码的路径、
#     以及「用 HTTP 库做语义调用」本身 —— 跨行花括号是写法约束，评审按同一口径看；HTTP 依赖由
#     第 1、2 条 tree 断言兜（reqwest / hyper / ureq 不在允许名单）。
#
# 需要 cargo（依赖树由 Cargo.lock 决定）；任一不过即非零退出。
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1

pass=0
fail=0
ok() { printf 'PASS %s\n' "$1"; pass=$((pass + 1)); }
ng() { printf 'FAIL %s\n' "$1"; fail=$((fail + 1)); }

# 不许出现在正常依赖树里的 crate 名（cargo tree --prefix none 每行第一个词）。
# 异步运行时 / HTTP：内核与 loader 都不跑在它们之上；fs 类 crate：文件读写走注入接口（不变式 6）。
FORBIDDEN='tokio|async-std|async-io|smol|mio|futures-io|reqwest|hyper|ureq|notify|walkdir|tempfile|fs-err|cap-std|rustix|nix'

check_tree() {
  local crate="$1"
  local tree
  if ! tree=$(cargo tree -p "$crate" -e normal --prefix none --locked 2>&1); then
    ng "$crate：cargo tree 失败"
    printf '%s\n' "$tree" | tail -5
    return
  fi
  local hits
  hits=$(printf '%s\n' "$tree" | awk '{print $1}' | grep -Ex "$FORBIDDEN" | sort -u || true)
  if [ -n "$hits" ]; then
    ng "$crate 的正常依赖里出现禁止的 crate：$(printf '%s' "$hits" | tr '\n' ' ')"
  else
    ok "$crate：正常依赖无 tokio / 异步运行时 / HTTP / fs crate"
  fi
}

check_tree cordis-core
check_tree cordis-loader
# 待补：cordis-core-macros 进 workspace 后由引入它的卡在这里加 check_tree cordis-core-macros。

# 代码面：std::fs / std::process / std::net 只允许出现在 crates/cordis-runtime/（不变式 6）。
PATTERN='std::(fs|process|net)|std::\{[^}]*\b(fs|process|net)\b'
hits=$(grep -rnE "$PATTERN" crates/ || true)
others=$(printf '%s\n' "$hits" | grep -v '^crates/cordis-runtime/' | grep -v '^$' || true)
if [ -n "$others" ]; then
  ng "std::fs / std::process / std::net 出现在 crates/cordis-runtime/ 之外："
  printf '%s\n' "$others"
else
  ok "std::fs / std::process / std::net 只命中 crates/cordis-runtime/（不变式 6）"
fi

echo
echo "# 结果：PASS $pass / FAIL $fail"
if [ "$fail" -ne 0 ]; then
  echo "check-deps 失败：$fail 项"
  exit 1
fi
