#!/usr/bin/env bash
# Tier 2（Wasm）语义对拍账本的差集门禁：bash scripts/check-wasm-parity-items.sh
#
# 判据（方案 v1.1 §10.1 的「语义对拍账本」）：docs/parity.md §10（「Tier 2（Wasm）语义对拍」节）的
# W-01–W-17 共 17 行，**每行都要有一条具名用例**，缺项 0。本脚本只做「账本行 ↔ crates/ 里的 #[test]
# 用例名」的差集：从每行的**判定列**抽 W-M4-xx 编号，映射到具名测试函数名前缀；差集非空即红（exit 非 0）。
# 与 scripts/check-parity-items.sh（M3 的 K13/O1/T1/T2/H1/H2/H3/L13 行为项）同形。
#
# 编号 → 用例名的映射（与 M3 的「组小写 + _b<n>_」同一套写法）：
#   - 判定列的 W-M4-<nn> → 前缀 `w_m4_<nn>_`（例如 W-M4-01 → `w_m4_01_`，W-M4-13 → `w_m4_13_`）；
#     一个编号下有多条用例算命中（前缀命中 ≥1 条即可）。
#   - 一行判定列列出多个 W-M4 编号时（如 W-01 的「W-M4-01、W-M4-11」）**每个编号都至少命中一条**才算
#     该行有具名用例；任一编号缺 → 该行计入缺项（这样 W-M4-13 这类被多行引用的编号不会因为别行命中
#     而被漏判）。
#
# 豁免 / 无编号行的口径（**不留成隐含行为**）：
#   - 本脚本**没有豁免**：方案 §10.1 写的是 17 行每条都要有具名用例（缺项 0），所以处置「不可表达」
#     的 W-16 / W-17 也照样算缺项，不按处置列放行（与 M3 的「处置不适用 + 用例为 —」豁免不同：那两行
#     的方案原文就是「无用例」，而 W-16 / W-17 的方案原文是「每条都要有具名用例」）。
#   - W-16 / W-17 的判定列按方案写「无（wasm.interface_unsupported）」「无（账本登记）」，抽不到
#     W-M4 编号 → 按**行号**要求具名用例：前缀 `w_16_` / `w_17_`（边界行为的具名 #[test]）。
#     这两条由 T10（端到端与对拍卡）补：W-16 = 装载前拒含 resource 的服务接口并报
#     `wasm.interface_unsupported`；W-17 = 同步回调链 A→B→A 返回 `err`（账本登记的是「不可表达」）。
#     补齐后本脚本即可走到「缺项 0」；本卡（T1）只落账本与门禁，不写用例、不接 CI（接 CI 归 T10）。
#   - 判定列写了 W-M4 编号以外的内容不影响抽取；W-M4 编号后面跟的括注（如 W-08 的「（共享集不含嵌套
#     断言）」）不参与映射，只取 W-M4-<nn> 这一段。
#
# 抽取范围：
#   - 账本行：docs/parity.md 的 §10 节（从 `## 10.` 到下一个 `## `）里、首列命中 `W-<nn>` 的**表格行**
#     （正文里提到 W 编号的句子不算）。判定列取该行最后一个单元格（行尾倒着取，避免正文里的竖线错位）。
#     抽到 0 行即显式失败（文档结构变了不静默放过）。
#   - 用例名：crates/ 下所有 `#[test]` 函数的函数名（tests/ 与 src 的单测都算）。`#[test]` 与 `fn` 之间
#     允许空行 / 别的属性 / `//` 注释行；`#[test]` 之后抽不到 `fn` 时**显式失败**（exit 1），
#     不静默丢用例。
#
# 只依赖 bash + awk + grep + sort + find（不需要 cargo / python / jq）：容器里与 CI 都能直接跑。
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1

parity='docs/parity.md'
if [ ! -f "$parity" ]; then
  echo "FAIL 找不到 $parity"
  exit 1
fi

# 1. §10 节里的账本表格行：每个 W 行输出一行「行号<TAB>判定列里的 W-M4 编号（逗号分隔，可能为空）」。
#    表格列序：| 行 | 行为 | 原生基线 | Wasm 落法 | 处置 | 判定 |
#    awk 的 split 用 "|" 切：cells[2] 是行号列、判定列从行尾倒着取（cells[count-1]）。
rows=$(
  awk '
    /^## 10\./ { in_t2 = 1; next }
    /^## / && in_t2 { in_t2 = 0 }
    in_t2 && /^\|/ {
      count = split($0, cells, "|")
      if (count < 6) next
      row = cells[2]
      gsub(/^[ \t]+|[ \t]+$/, "", row)
      if (row !~ /^W-[0-9]+$/) next
      judge = cells[count - 1]
      gsub(/^[ \t]+|[ \t]+$/, "", judge)
      ids = ""
      rest = judge
      while (match(rest, /W-M4-[0-9]+/)) {
        tok = substr(rest, RSTART, RLENGTH)
        ids = (ids == "" ? tok : ids "," tok)
        rest = substr(rest, RSTART + RLENGTH)
      }
      print row "\t" ids
    }
  ' "$parity"
)

# 2. crates/ 下所有 #[test] 函数的函数名（与 check-parity-items.sh 同一份抽取逻辑）。
if ! tests=$(
  find crates -name '*.rs' -print0 | xargs -0 awk '
    /^[ \t]*#\[test\]/ { want = 1; where = FILENAME ":" FNR; next }
    want {
      if ($0 ~ /^[ \t]*$/) next
      if ($0 ~ /^[ \t]*#\[/) next
      if ($0 ~ /^[ \t]*\/\//) next
      if ($0 ~ /fn[ \t]+[A-Za-z0-9_]+/) {
        line = $0
        sub(/^.*fn[ \t]+/, "", line)
        sub(/[(<].*$/, "", line)
        print line
        want = 0
        next
      }
      print "check-wasm-parity-items: #[test] at " where " is not followed by a fn" > "/dev/stderr"
      failed = 1
      want = 0
    }
    END { if (failed) exit 1 }
  '
); then
  echo 'check-wasm-parity-items 失败：有 #[test] 后面抽不到 fn（用例名抽取不完整，不判缺项）'
  exit 1
fi

total=0
hit=0
missing=0
ordered=$(printf '%s\n' "$rows" | sort -t $'\t' -k1,1)

while IFS=$'\t' read -r row ids; do
  [ -n "${row:-}" ] || continue
  total=$((total + 1))
  # 该行要求的具名用例前缀：有 W-M4 编号 → 每个编号一个前缀（w_m4_<nn>_）；没有 → 按行号（w_<nn>_）。
  prefixes=""
  if [ -n "${ids:-}" ]; then
    old_ifs=$IFS
    IFS=','
    for id in $ids; do
      IFS=$old_ifs
      prefix=$(printf '%s' "$id" | tr 'A-Z' 'a-z' | sed -e 's/-/_/g')_
      prefixes="$prefixes $prefix"
      IFS=','
    done
    IFS=$old_ifs
  else
    prefix=$(printf '%s' "$row" | tr 'A-Z' 'a-z' | sed -e 's/-/_/g')_
    prefixes=" $prefix"
  fi

  row_missing=""
  matched_all=""
  for prefix in $prefixes; do
    matched=$(printf '%s\n' "$tests" | grep "^${prefix}" || true)
    if [ -n "$matched" ]; then
      matched_all="$matched_all $(printf '%s' "$matched" | tr '\n' ' ')"
    else
      row_missing="$row_missing $prefix"
    fi
  done

  if [ -n "$row_missing" ]; then
    missing=$((missing + 1))
    echo "MISS  $row：缺具名用例前缀${row_missing}（crates/ 里没有对应 #[test]）"
  else
    hit=$((hit + 1))
    echo "PASS  $row →${matched_all}"
  fi
done <<< "$ordered"

echo
echo "# 结果：W 行 $total / 有具名用例 $hit / 缺项 $missing"
if [ "$total" -eq 0 ]; then
  echo 'check-wasm-parity-items 失败：一条 W 行都没从 docs/parity.md §10 抽到（文档结构变了？）'
  exit 1
fi
if [ "$missing" -ne 0 ]; then
  echo "check-wasm-parity-items 失败：缺项 $missing 个"
  exit 1
fi
echo 'check-wasm-parity-items 通过'
exit 0
