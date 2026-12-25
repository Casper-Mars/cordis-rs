#!/usr/bin/env bash
# 行为项差集门禁：bash scripts/check-parity-items.sh
#
# 判据（方案 §9.1 的「行为项门禁」/ §1.3.1 的 U1 口径）：docs/parity.md §9（「行为项（编号用例）」
# 节）各组行为项表里的**全部编号**（K13-B<n> / O1-B<n> / T1-B<n> / T2-B<n> / H1-B<n> / H2-B<n> /
# H3-B<n> / L13-B<n> / K2-B<n> / L4-B<n>）都要能对上 crates/ 里的**具名用例**；差集非空即红（exit 非 0）。
#
# 编号 → 用例名的映射：**组小写 + `_b<n>_` 前缀**（例如 K13-B4 → `k13_b4_`）。一个编号下有两条
# 用例（用例列写两条）算命中；同编号多行（T1-B1 与「T1-B1（子项）」）按一个编号算。
#
# 豁免规则（**按行内容判，不按编号硬编码**）：处置列写「不适用」**且**用例列是「—」的行没有用例，
# 不算缺项 —— 当前就是 O1-B5 / O1-B6 两行（parity §9 的 O1 表；理由写在行里）。这条规则同时写在
# docs/test-baseline.md 的 M3 汇总节。行被改成有处置 / 有用例，就立刻回到缺项判定里；反过来把一行
# 改成「不适用 + —」它才进豁免。
#
# 抽取范围：
#   - 编号：docs/parity.md 的 §9 节（从 `## 9.` 到下一个 `## `）里、首列命中 `<字母><数字>-B<数字>` 的
#     **表格行**（正文里提到编号的句子不算）。**不白名单组名**：以后加组（现在表里就有 L5 / L6 这类
#     编号在正文里被提到）时新行的 `<组>-B<n>` 照样进 total 与判定，不会被静默跳过；
#     这样的行的映射前缀就是「组小写 + _b<n>_」；
#   - 用例名：crates/ 下所有 `#[test]` 函数的函数名（tests/ 与 src 的单测都算）。`#[test]` 与 `fn` 之间
#     允许空行 / 别的属性 / `//` 注释行；但 `#[test]` 之后抽不到 `fn`（例如被注释掉、宏生成）时**显式
#     失败**（exit 1），不静默丢用例。
#
# 只依赖 bash + awk + grep + sort（不需要 cargo / python / jq）：CI 的 lint job 与容器里都能直接跑。
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1

parity='docs/parity.md'
if [ ! -f "$parity" ]; then
  echo "FAIL 找不到 $parity"
  exit 1
fi

# 1. §9 节里各行为项表的表格行：输出「编号<TAB>是否豁免（1 / 0）」，一行一行来（后面按编号合并）。
#    表格列序：| 编号 | 账本里的 dsh 行为 | 处置 | Rust 侧的可观察结果 | 用例 | 判法 |
#    awk 的 split 用 "|" 切：cells[2] 是编号列、cells[4] 是处置列；**用例列与判法列从行尾倒着取**
#    （split 的尾巴有个空串：cells[count-1] 是判法列、cells[count-2] 是用例列）—— 「可观察结果」那列里
#    有反引号包住的 [E|W|I|D] 这种竖线，正着数会被它错位，倒着数不受影响。
rows=$(
  awk '
    /^## 9\./ { in_m3 = 1; next }
    /^## / && in_m3 { in_m3 = 0 }
    in_m3 && /^\|/ {
      count = split($0, cells, "|")
      if (count < 8) next
      id = cells[2]
      gsub(/^[ \t]+|[ \t]+$/, "", id)
      if (!match(id, /^[A-Z]+[0-9]+-B[0-9]+/)) next
      num = substr(id, RSTART, RLENGTH)
      disposition = cells[4]
      gsub(/^[ \t]+|[ \t]+$/, "", disposition)
      cases = cells[count - 2]
      gsub(/^[ \t]+|[ \t]+$/, "", cases)
      exempt = 0
      if (disposition ~ /不适用/ && cases == "—") exempt = 1
      print num "\t" exempt
    }
  ' "$parity"
)

# 2. crates/ 下所有 #[test] 函数的函数名。
#    #[test] 与 fn 之间允许空行 / 别的属性 / // 注释行；抽不到 fn 就报错退出（不静默丢用例）。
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
      print "check-parity-items: #[test] at " where " is not followed by a fn" > "/dev/stderr"
      failed = 1
      want = 0
    }
    END { if (failed) exit 1 }
  '
); then
  echo 'check-parity-items 失败：有 #[test] 后面抽不到 fn（用例名抽取不完整，不判缺项）'
  exit 1
fi

# 3. 按编号合并（同编号多行：任一行非豁免→不豁免）。
declare -A exempt_of=()
while IFS=$'\t' read -r num exempt; do
  [ -n "${num:-}" ] || continue
  if [ -z "${exempt_of[$num]:-}" ]; then
    exempt_of["$num"]="$exempt"
  elif [ "$exempt" = "0" ]; then
    exempt_of["$num"]="0"
  fi
done <<< "$rows"

total=0
hit=0
exempt_count=0
missing=0
ordered=$(printf '%s\n' "${!exempt_of[@]}" | sort)

while IFS= read -r num; do
  [ -n "$num" ] || continue
  total=$((total + 1))
  # 编号 → 前缀：组小写 + _b<n>_（K13-B4 → k13_b4_）。
  prefix=$(printf '%s' "$num" | tr 'A-Z' 'a-z' | sed -e 's/-/_/')_
  if [ "${exempt_of[$num]}" = "1" ]; then
    exempt_count=$((exempt_count + 1))
    echo "SKIP  $num：处置「不适用」且用例为「—」，没有用例（豁免）"
    continue
  fi
  matched=$(printf '%s\n' "$tests" | grep "^${prefix}" || true)
  if [ -n "$matched" ]; then
    hit=$((hit + 1))
    echo "PASS  $num → $(printf '%s' "$matched" | tr '\n' ' ')"
  else
    missing=$((missing + 1))
    echo "MISS  $num：crates/ 里没有以 ${prefix} 开头的 #[test] 用例"
  fi
done <<< "$ordered"

echo
echo "# 结果：行为项编号 $total / 有具名用例 $hit / 不适用豁免 $exempt_count / 缺项 $missing"
if [ "$total" -eq 0 ]; then
  echo 'check-parity-items 失败：一条编号都没从 docs/parity.md §9 抽到（文档结构变了？）'
  exit 1
fi
if [ "$missing" -ne 0 ]; then
  echo "check-parity-items 失败：缺项 $missing 个"
  exit 1
fi
echo 'check-parity-items 通过'
exit 0
