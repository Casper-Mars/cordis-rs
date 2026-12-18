#!/usr/bin/env bash
# 依赖边界门：bash scripts/check-deps.sh（设计 §9.1 的三条断言）
#
#   1. cargo tree -p cordis-core -e normal   无 tokio / 异步运行时 / HTTP / fs crate；
#   2. cargo tree -p cordis-loader -e normal 无 tokio / 异步运行时 / HTTP / fs crate；
#   3. grep -rn 'std::fs' crates/ 只命中 crates/cordis-runtime/（不变式 6：唯一直接碰文件系统的库位置）。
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

# 3. 直接碰文件系统的库位置只能有 cordis-runtime。
hits=$(grep -rn 'std::fs' crates/ || true)
others=$(printf '%s\n' "$hits" | grep -v '^crates/cordis-runtime/' | grep -v '^$' || true)
if [ -n "$others" ]; then
  ng "std::fs 出现在 crates/cordis-runtime/ 之外："
  printf '%s\n' "$others"
else
  ok "std::fs 只命中 crates/cordis-runtime/（不变式 6）"
fi

echo
echo "# 结果：PASS $pass / FAIL $fail"
if [ "$fail" -ne 0 ]; then
  echo "check-deps 失败：$fail 项"
  exit 1
fi
