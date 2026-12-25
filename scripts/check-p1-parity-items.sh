#!/usr/bin/env bash
# P1 行为项差集门禁：bash scripts/check-p1-parity-items.sh
#
# 判据（P1-01 技术方案 §9.3 的「scripts/check-p1-parity-items.sh（新）」一行）：docs/parity-p1.md §9
# （「行为项」节）各组的**全部编号**（P101-B1 … P101-B29，后续 P102 … 同规则追加）都要能对上 crates/
# 里的**具名用例**；差集非空即红（exit 非 0）。与既有门 scripts/check-parity-items.sh 同一套口径，
# 只换账本页与编号前缀。
#
# 编号 → 用例名的映射：**组小写 + `_b<n>_` 前缀**（例如 P101-B4 → `p101_b4_`）。一个编号下有两条
# 用例（用例列写两条）算命中；同编号多行（如 `P101-B4（子项）`）按一个编号算。
#
# 豁免规则（**按行内容判，不按编号硬编码**，照 scripts/check-parity-items.sh）：处置列写「不适用」
# **且**用例列是「—」的行没有用例，不算缺项。当前 P101 组 29 行**豁免 0 行**（全部落地、全部有具名
# 用例）；行被改成有用例 / 有处置，就立刻回到缺项判定里；反过来把一行改成「不适用 + —」它才进豁免。
#
# 抽取范围：
#   - 编号：docs/parity-p1.md 的 §9 节（从 `## 9.` 到下一个 `## `）里、按表头定位「编号 / 处置 / 用例」
#     三列后、编号列命中 `P1<数字>-B<数字>` 的**表格行**（正文里提到编号的句子不算）。**不白名单组名**：
#     以后加组（P102 …）时新行的 `P1xx-B<n>` 照样进 total 与判定，不会被静默跳过；映射前缀就是
#     「组小写 + _b<n>_」；表格列序照 docs/parity.md §9（编号 / 账本里的 dsh 行为 / 处置 / Rust 侧的
#     可观察结果 / 用例 / 判法）+ 末尾的来源列，**按表头名取列**，不靠固定列号；
#   - 用例名：crates/ 下所有 `#[test]` 函数的函数名（tests/ 与 src 的单测都算）。`#[test]` 与 `fn` 之间
#     允许空行 / 别的属性 / `//` 注释行；但 `#[test]` 之后抽不到 `fn`（例如被注释掉、宏生成）时**显式
#     失败**（exit 1），不静默丢用例；
#   - 空集显式失败：§9 一条编号都抽不到、或一条 `#[test]` 函数名都抽不到 → 直接红，不静默跳过。
#
# 当前条数（2026-12-25，P101 组）：**29 行 / 有具名用例 29 / 不适用豁免 0 / 缺项 0**；齐了时输出
# 「29 行 / 缺项 0」并 exit 0。P1-01 / T3 落页时同步接进 CI 的 `lint` job 与 `make check-p1-parity`。
#
# 只依赖 bash + awk + grep + sort（不需要 cargo / python / jq）：CI 的 lint job 与容器里都能直接跑。
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1

ledger='docs/parity-p1.md'
if [ ! -f "$ledger" ]; then
  echo "FAIL 找不到 $ledger"
  exit 1
fi

# 1. §9 节里各行为项表的表格行：按表头定位三列，输出「编号<TAB>是否豁免（1 / 0）」。
#    表格列序（照 docs/parity.md §9）：| 编号 | 账本里的 dsh 行为 | 处置 | Rust 侧的可观察结果 | 用例 | 判法 |
#    本页末尾另加 | 来源（e018ed8） |。按表头名取列，行里别的列含 `|` 也不会错位。
rows=$(
  awk '
    function trim(s) { gsub(/^[ \t]+|[ \t]+$/, "", s); return s }
    /^## 9\./ { in_sec = 1; next }
    in_sec && /^## / { in_sec = 0; next }
    !in_sec { next }
    /^\|/ {
      count = split($0, cells, "|")
      h_id = 0; h_disp = 0; h_case = 0
      for (i = 1; i <= count; i++) {
        t = trim(cells[i])
        if (t == "编号") h_id = i
        else if (t == "处置") h_disp = i
        else if (t == "用例") h_case = i
      }
      if (h_id && h_disp && h_case) { idx_id = h_id; idx_disp = h_disp; idx_case = h_case; next }
      if (!idx_id) {
        print "check-p1-parity-items: §9 的表格行出现在表头之前（文档结构变了？）" > "/dev/stderr"
        failed = 1
        next
      }
      if (count <= idx_id || count <= idx_disp || count <= idx_case) next
      id = trim(cells[idx_id])
      if (!match(id, /^P1[0-9]+-B[0-9]+/)) next
      num = substr(id, RSTART, RLENGTH)
      disposition = trim(cells[idx_disp])
      cases = trim(cells[idx_case])
      exempt = 0
      if (disposition ~ /不适用/ && cases == "—") exempt = 1
      print num "\t" exempt
    }
    END { if (failed) exit 1 }
  ' "$ledger"
) || {
  echo 'check-p1-parity-items 失败：docs/parity-p1.md §9 的表格解析失败（不判缺项）'
  exit 1
}

# 2. crates/ 下所有 #[test] 函数的函数名。
#    #[test] 与 fn 之间允许空行 / 别的属性 / // 注释行；抽不到 fn 就报错退出（不静默丢用例）。
shopt -s globstar nullglob
files=(crates/**/*.rs)
if [ "${#files[@]}" -eq 0 ]; then
  echo 'check-p1-parity-items 失败：crates/ 下一个 .rs 文件都没抽到（目录结构变了？）'
  exit 1
fi
if ! tests=$(
  awk '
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
      print "check-p1-parity-items: #[test] at " where " is not followed by a fn" > "/dev/stderr"
      failed = 1
      want = 0
    }
    END { if (failed) exit 1 }
  ' "${files[@]}"
); then
  echo 'check-p1-parity-items 失败：有 #[test] 后面抽不到 fn（用例名抽取不完整，不判缺项）'
  exit 1
fi
if [ -z "$tests" ]; then
  echo 'check-p1-parity-items 失败：crates/ 里一条 #[test] 函数名都没抽到（抽取范围变了？）'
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
  # 编号 → 前缀：组小写 + _b<n>_（P101-B4 → p101_b4_）。不依赖 tr / sed。
  prefix="${num,,}"
  prefix="${prefix//-/_}_"
  if [ "${exempt_of[$num]}" = "1" ]; then
    exempt_count=$((exempt_count + 1))
    echo "SKIP  $num：处置「不适用」且用例为「—」，没有用例（豁免）"
    continue
  fi
  matched=$(printf '%s\n' "$tests" | grep "^${prefix}" || true)
  if [ -n "$matched" ]; then
    hit=$((hit + 1))
    echo "PASS  $num → ${matched//$'\n'/ }"
  else
    missing=$((missing + 1))
    echo "MISS  $num：crates/ 里没有以 ${prefix} 开头的 #[test] 用例"
  fi
done <<< "$ordered"

echo
echo "# 结果：行为项编号 $total / 有具名用例 $hit / 不适用豁免 $exempt_count / 缺项 $missing"
if [ "$total" -eq 0 ]; then
  echo 'check-p1-parity-items 失败：一条编号都没从 docs/parity-p1.md §9 抽到（文档结构变了？）'
  exit 1
fi
if [ "$missing" -ne 0 ]; then
  echo "check-p1-parity-items 失败：缺项 $missing 个"
  exit 1
fi
echo "P1 行为账本：${total} 行 / 缺项 ${missing}"
echo 'check-p1-parity-items 通过'
exit 0
