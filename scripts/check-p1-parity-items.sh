#!/usr/bin/env bash
# P1 行为项差集门禁：bash scripts/check-p1-parity-items.sh
#
# 判据（P1-01 技术方案 §9.3 的「scripts/check-p1-parity-items.sh（新）」一行；口径补记 3 收紧）：
# docs/parity-p1.md §9（「行为项」节）各组的**全部编号**（P101-B1 … P101-B29、P102-B1 … P102-B25 里本轮的 22 行、
# P103-B1 … P103-B39、P104-B1 … P104-B29、P105-B1 … P105-B33、P106-B1 … P106-B33、P107-B1 … P107-B72，后续 P108 … 同规则追加）
# 都要能对上 crates/ 里的**具名用例**；差集非空即红（exit 非 0）。与既有门 scripts/check-parity-items.sh
# 同一套口径，只换账本页与编号前缀，并多两条判据与两个期望条数硬断言（见下）。
#
# 两条判据（都过才算命中，红时分清是哪一条）：
#   1. 编号覆盖：**组小写 + `_b<n>_` 前缀**（例如 P101-B4 → `p101_b4_`）。一个编号下有两条用例
#      （用例列写多个名字）算命中；同编号多行（如 `P101-B4（子项）`）按一个编号算。红时打印「编号没覆盖」。
#   2. 用例列逐字判据：§9 用例列反引号里的**每个名字**都必须**逐字等于** crates/ 里真实存在的
#      `#[test]` 函数名（不是前缀匹配）**且必须以该编号的 prefix 开头**（归属同一编号，不许张冠李戴）。
#      红时打印「用例列的名字不存在」（点名编号、名字与该前缀）。理由：账本里写着一个不存在的
#      用例名而门不红，就是验收标准在漂移（账本自己在说谎）。
#
# 豁免规则（**按行内容判，不按编号硬编码**，照 scripts/check-parity-items.sh）：处置列写「不适用」
# **且**用例列是「—」的行没有用例，不算缺项；**判法列必须非空**（写明为什么不适用），空则红。
# 当前 P101 组 29 行 + P102 组 22 行 + P103 组 39 行 + P104 组 29 行 + P105 组 33 行 + P106 组 33 行 + P107 组 72 行 = 257 行**豁免 0 行**（全部落地、全部有具名用例）；行被改成有用例 / 有处置，就立刻回到
# 缺项判定里；反过来把一行改成「不适用 + —」它才进豁免。
#
# 抽取结果怎么比对（不经过管道，别改回 `printf … | grep`）：`$tests` 是所有 `#[test]` 函数名的多行文本，
# 用例名涨到上千条（~60KB）后，`printf '%s\n' "$tests" | grep -q` 会在 grep 命中提前退出时把 printf 打成
# SIGPIPE；脚本头是 `set -uo pipefail`，于是整条管道非 0、把「名字存在」误判成「名字不存在」（CI 上的 flake）。
# 两处比较都改用 here-string（`grep … <<< "$tests"`）：没有管道就没有 SIGPIPE，输出 / 计数 / 判据不变。
#
# 期望条数硬断言（照 scripts/check-parity-refs.py 顶部常数的写法，**-eq 硬比较、不许写成 >=**）：
#   EXPECTED_TOTAL=257 —— §9 的编号总数（P101 29 + P102 22 + P103 39 + P104 29 + P105 33 + P106 33 + P107 72；防删行：删一行即红）
#   EXPECTED_EXEMPT=0  —— 不适用豁免数（本期零豁免：想豁免得同时改常数，在 PR diff 里显形）
# 不符即红并打印「EXPECTED_TOTAL 期望 257 实际 <数>」/「EXPECTED_EXEMPT 期望 0 实际 <数>」。
# 这两个常数是这组数字在仓内的**唯一判据**：本注释 / docs/parity-p1.md §2 与 §9「当前结果」里的条数
# 以常数为准；账本增删行 / 加豁免时同步改常数与文档。
#
# 抽取范围：
#   - 编号：docs/parity-p1.md 的 §9 节（从 `## 9.` 到下一个 `## `）里、按表头定位「编号 / 处置 /
#     用例 / 判法」四列后、编号列命中 `P1<数字>-B<数字>` 的**表格行**（正文里提到编号的句子不算）。
#     **不白名单组名**：以后加组（P102 …）时新行的 `P1xx-B<n>` 照样进 total 与判定，不会被静默跳过；
#     映射前缀就是「组小写 + _b<n>_」；表格列序照 docs/parity.md §9（编号 / 账本里的 dsh 行为 / 处置 /
#     Rust 侧的可观察结果 / 用例 / 判法）+ 末尾的来源列，**按表头名取列**，不靠固定列号；
#   - 用例名：crates/ 下所有 `#[test]` 函数的函数名（tests/ 与 src 的单测都算）。`#[test]` 与 `fn` 之间
#     允许空行 / 别的属性 / `//` 注释行；但 `#[test]` 之后抽不到 `fn`（例如被注释掉、宏生成）时**显式
#     失败**（exit 1），不静默丢用例；
#   - 空集显式失败：§9 一条编号都抽不到、或一条 `#[test]` 函数名都抽不到 → 直接红，不静默跳过。
#
# 当前条数（2027-01-01，P101 + P102 + P103 + P104 + P105 + P106 + P107 组）：**257 行 / 有具名用例 257 / 不适用豁免 0 / 缺项 0 / 用例列名字不符 0**；
# 齐了时输出「257 行 / 缺项 0」并 exit 0。已接进 CI 的 `gates` job 与 `make check-p1-parity`。
#
# 只依赖 bash + awk + grep + sort（不需要 cargo / python / jq）：CI 的 gates job 与容器里都能直接跑。
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1

# 期望条数硬断言（照 scripts/check-parity-refs.py 顶部常数的写法）。**必须 -eq 比较，不许 >= 软化**。
EXPECTED_TOTAL=257
EXPECTED_EXEMPT=0

ledger='docs/parity-p1.md'
if [ ! -f "$ledger" ]; then
  echo "FAIL 找不到 $ledger"
  exit 1
fi

# 1. §9 节里各行为项表的表格行，输出三类记录（TAB 分隔）：
#      ROW  <编号> <是否豁免 1/0> <判法列是否非空 1/0>
#      CASE <编号> <用例列反引号里的用例名>
#      NONAME <编号>（非豁免行用例列没有反引号名字）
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
      h_id = 0; h_disp = 0; h_case = 0; h_verdict = 0
      for (i = 1; i <= count; i++) {
        t = trim(cells[i])
        if (t == "编号") h_id = i
        else if (t == "处置") h_disp = i
        else if (t == "用例") h_case = i
        else if (t == "判法") h_verdict = i
      }
      if (h_id && h_disp && h_case && h_verdict) {
        idx_id = h_id; idx_disp = h_disp; idx_case = h_case; idx_verdict = h_verdict
        next
      }
      if (!idx_id) {
        print "check-p1-parity-items: §9 的表格行出现在表头之前（文档结构变了？）" > "/dev/stderr"
        failed = 1
        next
      }
      if (count <= idx_id || count <= idx_disp || count <= idx_case || count <= idx_verdict) next
      id = trim(cells[idx_id])
      if (!match(id, /^P1[0-9]+-B[0-9]+/)) next
      num = substr(id, RSTART, RLENGTH)
      disposition = trim(cells[idx_disp])
      cases = trim(cells[idx_case])
      verdict = trim(cells[idx_verdict])
      exempt = 0
      if (disposition ~ /不适用/ && cases == "—") exempt = 1
      vp = (verdict == "") ? 0 : 1
      print "ROW\t" num "\t" exempt "\t" vp
      rest = cases
      names = 0
      while (match(rest, /`[^`]+`/)) {
        nm = substr(rest, RSTART + 1, RLENGTH - 2)
        if (nm != "") { print "CASE\t" num "\t" nm; names++ }
        rest = substr(rest, RSTART + RLENGTH)
      }
      if (!exempt && names == 0) print "NONAME\t" num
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

# 3. 按编号合并：豁免任一非豁免行→不豁免；豁免行判法列为空→按「任一行」记下（合并之外无条件判，
#    同编号多行时兄弟行把 exempt_of 置 0 也不能让这条锁失声）；用例列名字按编号收集。
declare -A exempt_of=()
declare -A verdict_bad_of=()
declare -A names_of=()
declare -A noname_of=()
while IFS=$'\t' read -r kind a b c; do
  [ -n "${kind:-}" ] || continue
  case "$kind" in
    ROW)
      num="$a"; ex="$b"; vp="$c"
      if [ -z "${exempt_of[$num]:-}" ]; then
        exempt_of["$num"]="$ex"
      elif [ "$ex" = "0" ]; then
        exempt_of["$num"]="0"
      fi
      if [ "$ex" = "1" ] && [ "$vp" = "0" ]; then
        verdict_bad_of["$num"]="1"
      fi
      ;;
    CASE)
      if [ -n "${names_of[$a]:-}" ]; then
        names_of["$a"]="${names_of[$a]}"$'\n'"$b"
      else
        names_of["$a"]="$b"
      fi
      ;;
    NONAME)
      noname_of["$a"]="1"
      ;;
  esac
done <<< "$rows"

total=0
hit=0
exempt_count=0
exempt_verdict_bad=0
missing=0
name_bad=0
fail=0
ordered=$(printf '%s\n' "${!exempt_of[@]}" | sort)

while IFS= read -r num; do
  [ -n "$num" ] || continue
  total=$((total + 1))
  # 编号 → 前缀：组小写 + _b<n>_（P101-B4 → p101_b4_）。不依赖 tr / sed。
  prefix="${num,,}"
  prefix="${prefix//-/_}_"
  # 豁免行判法列必填：按「任一行」记（verdict_bad_of），在豁免合并之外无条件判。
  if [ "${verdict_bad_of[$num]:-0}" = "1" ]; then
    exempt_verdict_bad=$((exempt_verdict_bad + 1))
    echo "FAIL  $num：豁免行判法列为空 —— 处置「不适用」且用例为「—」的行必须在判法列写清理由"
  fi
  if [ "${exempt_of[$num]}" = "1" ]; then
    exempt_count=$((exempt_count + 1))
    echo "SKIP  $num：处置「不适用」且用例为「—」，没有用例（豁免）"
    continue
  fi
  # 判据 1：编号覆盖（组小写 + _b<n>_ 前缀）
  matched=$(grep "^${prefix}" <<< "$tests" || true)
  prefix_ok=0
  if [ -n "$matched" ]; then prefix_ok=1; fi
  # 判据 2：用例列逐字判据（反引号里的每个名字都要逐字等于一个 #[test] 函数名，且必须以该编号前缀开头）
  name_ok=1
  names="${names_of[$num]:-}"
  if [ -z "$names" ] || [ "${noname_of[$num]:-0}" = "1" ]; then
    name_ok=0
    echo "FAIL  $num：用例列的名字不存在 —— 用例列没有反引号用例名，无法逐字核对"
  else
    while IFS= read -r nm; do
      [ -n "$nm" ] || continue
      if ! grep -Fxq -- "$nm" <<< "$tests"; then
        name_ok=0
        echo "FAIL  $num：用例列的名字不存在 —— 「$nm」不是 crates/ 里的 #[test] 函数名"
        continue
      fi
      case "$nm" in
        "$prefix"*) ;;
        *)
          name_ok=0
          echo "FAIL  $num：用例列的名字不存在 —— 「$nm」不是 $num 自己的用例（应以 ${prefix} 开头，用例列不能张冠李戴）"
          ;;
      esac
    done <<< "$names"
  fi
  if [ "$name_ok" = "0" ]; then name_bad=$((name_bad + 1)); fi
  if [ "$prefix_ok" = "0" ]; then
    missing=$((missing + 1))
    echo "MISS  $num：编号没覆盖 —— crates/ 里没有以 ${prefix} 开头的 #[test] 用例"
  fi
  # 两条判据都过才算命中
  if [ "$prefix_ok" = "1" ] && [ "$name_ok" = "1" ]; then
    hit=$((hit + 1))
    echo "PASS  $num → ${matched//$'\n'/ }"
  fi
done <<< "$ordered"

echo
echo "# 结果：行为项编号 $total / 有具名用例 $hit / 不适用豁免 $exempt_count / 缺项 $missing / 用例列名字不符 $name_bad"
if [ "$total" -eq 0 ]; then
  echo 'check-p1-parity-items 失败：一条编号都没从 docs/parity-p1.md §9 抽到（文档结构变了？）'
  exit 1
fi
if [ "$total" -ne "$EXPECTED_TOTAL" ]; then
  echo "FAIL EXPECTED_TOTAL 期望 ${EXPECTED_TOTAL} 实际 ${total}（docs/parity-p1.md §9 的编号总数不符；账本增删行要同步脚本顶部 EXPECTED_TOTAL）"
  fail=1
fi
if [ "$exempt_count" -ne "$EXPECTED_EXEMPT" ]; then
  echo "FAIL EXPECTED_EXEMPT 期望 ${EXPECTED_EXEMPT} 实际 ${exempt_count}（不适用豁免数不符；想豁免就要同时改 EXPECTED_EXEMPT，在 diff 里显形）"
  fail=1
fi
if [ "$exempt_verdict_bad" -ne 0 ]; then
  echo "check-p1-parity-items 失败：豁免行判法列空 $exempt_verdict_bad 个（不适用必须写明理由）"
  fail=1
fi
if [ "$missing" -ne 0 ]; then
  echo "check-p1-parity-items 失败：缺项 $missing 个（编号没覆盖）"
  fail=1
fi
if [ "$name_bad" -ne 0 ]; then
  echo "check-p1-parity-items 失败：用例列名字不符 $name_bad 个（用例列的名字不存在）"
  fail=1
fi
if [ "$fail" -ne 0 ]; then
  exit 1
fi
echo "P1 行为账本：${total} 行 / 缺项 ${missing}"
echo 'check-p1-parity-items 通过'
exit 0
