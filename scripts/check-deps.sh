#!/usr/bin/env bash
# 依赖边界门：bash scripts/check-deps.sh
#
# 覆盖设计里的六条断言：§5.2 / §9.1 的三条 tree（core / core-macros / loader）+ M3 的插件包 tree 两条
# （cordis-plugin-logger-console 与 cordis-plugin-timer）+ §9.1 的代码面 grep 一条（std::fs / std::process / std::net）：
#
#   1. §5.2 / §9.1 的 tree 断言之一：cargo tree -p cordis-core -e normal 无 tokio / 异步运行时 /
#      HTTP / fs crate；
#   2. §5.2 的 tree 断言之二：cargo tree -p cordis-core-macros -e normal 只允许编译期依赖
#      （syn / quote / proc-macro2 / unicode-ident），不依赖任何运行时 crate（尤其不依赖 core）；
#   3. §5.2 / §9.1 的 tree 断言之三：cargo tree -p cordis-loader -e normal 无 tokio / 异步运行时 /
#      HTTP / fs crate；
#   4. §9.1 的插件包 tree 断言（M3 起逐包加，每卡自带一条）：cargo tree -p cordis-plugin-timer -e normal
#      与 cargo tree -p cordis-plugin-logger-console -e normal 都无 tokio / 异步运行时 / HTTP / fs crate
#      （timer：时间只从注入的 TimerDriver 来，不变式 6 的 Clock 条款；断言不验允许名单）；
#   5. §9.1 的代码面断言：std::fs / std::process / std::net 只命中 crates/cordis-runtime/
#      （不变式 6：唯一直接碰文件系统 / 进程的库位置）。
#
# 第 5 条（代码面 grep）的匹配与已知盲区：
#   - 匹配 std::fs / std::process / std::net 的任意出现，以及同一行内的花括号写法
#     `use std::{..., fs/process/net, ...}`（benign 的花括号导入如 `use std::{fmt, path::Path}` 不报）。
#   - 盖不住：花括号写法跨行（`use std::{` 与 `fs,` 分行）、经由别名 / 宏 / 生成代码的路径、
#     以及「用 HTTP 库做语义调用」本身 —— 跨行花括号是写法约束，评审按同一口径看；HTTP 依赖由
#     第 1、3、4 条 tree 断言兜（reqwest / hyper / ureq 不在允许名单）。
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

# 拉一棵正常依赖树，输出「每行第一个词」（crate 名）；失败时返回非零并在 stderr 打尾部。
tree_names() {
  local crate="$1"
  local tree
  if ! tree=$(cargo tree -p "$crate" -e normal --prefix none --locked 2>&1); then
    printf '%s\n' "$tree" | tail -5 >&2
    return 1
  fi
  printf '%s\n' "$tree" | awk '{print $1}'
}

check_tree() {
  local crate="$1"
  local names
  if ! names=$(tree_names "$crate"); then
    ng "$crate：cargo tree 失败"
    return
  fi
  local hits
  hits=$(printf '%s\n' "$names" | grep -Ex "$FORBIDDEN" | sort -u || true)
  if [ -n "$hits" ]; then
    ng "$crate 的正常依赖里出现禁止的 crate：$(printf '%s' "$hits" | tr '\n' ' ')"
  else
    ok "$crate：正常依赖无 tokio / 异步运行时 / HTTP / fs crate"
  fi
}

# cordis-core-macros 是编译期 crate：只允许 syn / quote / proc-macro2 / unicode-ident（+ 自己）。
check_macros_tree() {
  local names
  if ! names=$(tree_names cordis-core-macros); then
    ng "cordis-core-macros：cargo tree 失败"
    return
  fi
  local allowed='syn|quote|proc-macro2|unicode-ident'
  local unexpected
  unexpected=$(printf '%s\n' "$names" | grep -vx 'cordis-core-macros' | grep -Evx "$allowed" | sort -u || true)
  if [ -n "$unexpected" ]; then
    ng "cordis-core-macros 的正常依赖里出现 allow-list 之外的 crate：$(printf '%s' "$unexpected" | tr '\n' ' ')"
  else
    ok "cordis-core-macros：正常依赖只有 syn / quote / proc-macro2 / unicode-ident（不依赖任何运行时 crate）"
  fi
}

check_tree cordis-core
check_macros_tree
check_tree cordis-loader
# M3 的插件包逐包断言（方案 §9.1：五个插件包各自的正常依赖树同口径，逐卡自带一条）：
# timer 与 logger-console 都只到 cordis-core（+ serde_json）。
check_tree cordis-plugin-logger-console
check_tree cordis-plugin-timer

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
