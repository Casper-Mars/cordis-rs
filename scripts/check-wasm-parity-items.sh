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
# 行号前缀分支（边界行专用，**不是**抽不到编号的兜底）：
#   - 只有**处置列含「不可表达」且判定列以「无」开头**的边界行（现在就是 W-16 / W-17）才走行号前缀
#     分支：前缀 `w_16_` / `w_17_`（这两条由 T10 补：W-16 = 装载前拒含 resource 的服务接口并报
#     `wasm.interface_unsupported`；W-17 = 同步回调链 A→B→A 返回 `err`）。
#   - 其余行（处置列不含「不可表达」）判定列一个 W-M4 编号都抽不到时**直接判红**（exit 1），报出行号、
#     处置列与判定列原文，**绝不回退到行号前缀** —— 例如把 W-15 的判定列改成「无」再补一条
#     `w_15_fake`，本脚本判红（W-15 处置是「形态替换」，不是边界行）。
#   - 本脚本对 17 行**没有豁免**：W-16 / W-17 也照样要具名用例（方案 §10.1「每条都要有一条具名用例」）。
#
# 命中集只算「真会跑的用例」—— 整片用例被 ignore / 被 cfg 关掉时门禁不会走绿：
#   - `#[ignore]`（含 `#[ignore = "…"]`）的用例**不算命中**；只要它以任一被要求的前缀开头，该前缀
#     就不算命中（即使另有正常用例）、该行计入缺项，本脚本**判红**并打印它的「文件:行」—— 被 ignore
#     的用例不执行，不能算数。游离的 `#[ignore]` 贴在**非 `#[test]`** 的 fn / 语句上时不向后污染
#     下一个用例（不在 pending_test 状态时遇到 fn 或语句结束就复位）。
#   - 被 `#[cfg(...)]` 包住 / 关掉的用例**不算命中**，但只看得见**同一个文件内**的包法：直接贴在
#     `#[test]` 上的 cfg、包住它的 mod / impl / fn 的 cfg、以及文件级 `#![cfg(...)]` 都算。凡以某条
#     被要求前缀开头的 cfg 用例都打印「EXCLUDED 用例名（文件:行）」（被排除清单）；同前缀没有正常用例
#     时该行计入缺项。`#[cfg(test)]` 视为测试构建下为真（不算关掉，否则 src 里的 `#[cfg(test)] mod
#     tests` 单测全被误排除）；其余任何 `#[cfg(...)]` 一律保守当作「可能关掉」（不求值 cfg 表达式，
#     只按文本判）。
#   - 去重：同一条 `#[ignore]` / `#[cfg]` 用例被多行引用的同一前缀命中时，按**用例名**去重 ——
#     IGNORE / EXCLUDED 只打印一次、计数只算一条（但被它挡掉的那些账本行仍各自计入缺项）。
#   - 已知盲区：
#     ① **跨文件的 mod 门控看不见**：`#[cfg(<非 test>)] mod x;` 引到 x.rs / x/mod.rs 这种外部模块门控
#     本脚本不做模块解析、识别不了（那种文件里的 `#[test]` 仍按正常用例算）；当前仓库没有 cfg 门控的
#     W 用例，T10 写 W 用例时不要用跨文件 cfg 门控；
#     ② cfg 按文本判（不求值），字符串 / 注释里的花括号已尽量剥掉；跨行 `/* */` 注释里的花括号不参与
#     判断（仓库当前无跨行块注释）。
#
# 抽取范围：
#   - 账本行：docs/parity.md 的 §10 节（从 `## 10.` 到下一个 `## `）里、首列命中 `W-<nn>` 的**表格行**
#     （正文里提到 W 编号的句子不算）。列序 | 行 | 行为 | 原生基线 | Wasm 落法 | 处置 | 判定 |：处置列
#     与判定列从行尾倒着取（正文里的竖线不影响）。
#     **行数硬断言**：方案 §10.1 就是 W-01–W-17 共 17 行 —— 解析出的行数 ≠ 17、缺号 / 重号 / 表外
#     编号一律判红，并写明缺了哪几行（「是不是有行没解析出来」）；§10 里**列数不足 8 的表格行**
#     （行尾竖线缺失 / 该行被截断）**不静默跳过**：报出「文件:行」并判红。
#   - 用例名：crates/ 下所有 `#[test]` 函数的函数名（tests/ 与 src 的单测都算）。`#[test]` 与 `fn`
#     可以同行（`#[test] fn foo() {}`）也可以隔空行 / 别的属性 / `//` 注释行；`#[test]` 之后抽不到 `fn`
#     时**显式失败**（exit 1），不静默丢用例；`#[ignore]` / `#[cfg(...)]` 按上面的规则带标记。
#
# 只依赖 bash + awk + grep + sort + find + xargs + tr + sed（不需要 cargo / python / jq）：
# 容器里与 CI 都能直接跑。
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1

parity='docs/parity.md'
if [ ! -f "$parity" ]; then
  echo "FAIL 找不到 $parity"
  exit 1
fi

# 1. §10 节里的账本表格行：输出两类记录
#    ROW<TAB>行号<TAB>处置列<TAB>判定列<TAB>判定列里的 W-M4 编号（逗号分隔）
#    BAD<TAB>行号（可能为空）<TAB>文件:行<TAB>失败原因（列数不足 8 的表格行不静默跳过）
row_output=$(
  awk '
    /^## 10\./ { in_t2 = 1; next }
    /^## / && in_t2 { in_t2 = 0 }
    in_t2 && /^\|/ {
      count = split($0, cells, "|")
      row = cells[2]
      gsub(/^[ \t]+|[ \t]+$/, "", row)
      if (row ~ /^W-[0-9]+$/ && count >= 8) {
        disposition = cells[count - 2]
        gsub(/^[ \t]+|[ \t]+$/, "", disposition)
        judge = cells[count - 1]
        gsub(/^[ \t]+|[ \t]+$/, "", judge)
        ids = ""
        rest = judge
        while (match(rest, /W-M4-[0-9]+/)) {
          tok = substr(rest, RSTART, RLENGTH)
          ids = (ids == "" ? tok : ids "," tok)
          rest = substr(rest, RSTART + RLENGTH)
        }
        print "ROW\t" row "\t" disposition "\t" judge "\t" ids
      } else if (count < 8) {
        where = FILENAME ":" FNR
        if (row ~ /^W-[0-9]+$/) {
          print "BAD\t" row "\t" where "\t列数 " count " < 8（表格列数不足：行尾竖线缺失 / 该行被截断？）"
        } else {
          print "BAD\t\t" where "\t列数 " count " < 8（§10 的表格行列数不足：行尾竖线缺失 / 该行被截断？）"
        }
      }
    }
  ' "$parity"
)
bad_rows=$(printf '%s\n' "$row_output" | awk -F'\t' '$1=="BAD" {print $2 "\t" $3 "\t" $4}')
rows=$(printf '%s\n' "$row_output" | awk -F'\t' '$1=="ROW" {print $2 "\t" $3 "\t" $4 "\t" $5}')

# 2. crates/ 下所有 #[test] 用例：每行输出「函数名<TAB>文件:行<TAB>是否 ignore（1/0）<TAB>是否 cfg 关掉（1/0）」。
#    awk 里带一个按花括号的 scope 栈：被 #[cfg(...)] 属性包住的 mod / impl / fn 作用域压栈，作用域内的
#    用例算 cfg 关掉；#[cfg(test)] 不算（测试构建下为真）。字符串与 // 注释在判花括号前先剥掉。
if ! records=$(
  find crates -name '*.rs' -print0 | xargs -0 awk '
    function strip_noise(s,    t) {
      t = s
      gsub(/\\"/, "  ", t)
      gsub(/"[^"]*"/, "\"\"", t)
      gsub(/\/\*[^*]*\*\//, "", t)
      sub(/\/\/.*$/, "", t)
      return t
    }
    function has_cfg_gate(s,    rest, i, n, ch, depthp, inner) {
      rest = s
      while (match(rest, /#!?\[cfg\(/)) {
        i = RSTART + RLENGTH
        depthp = 1
        inner = ""
        n = length(rest)
        while (i <= n && depthp > 0) {
          ch = substr(rest, i, 1)
          if (ch == "(") { depthp++; if (depthp > 1) inner = inner ch }
          else if (ch == ")") { depthp--; if (depthp > 0) inner = inner ch }
          else inner = inner ch
          i++
        }
        gsub(/^[ \t]+|[ \t]+$/, "", inner)
        if (inner != "test") return 1
        rest = substr(rest, i)
      }
      return 0
    }
    FNR == 1 {
      file_gated = 0
      depth = 0
      gated_open = 0
      pending_test = 0
      pending_ignore = 0
      pending_cfg = 0
      test_where = ""
      delete scope_gate
    }
    {
      code = strip_noise($0)
      if (code ~ /#!\[cfg\(/) {
        if (has_cfg_gate(code)) file_gated = 1
      }
      if (code ~ /#\[ignore[ \t]*(=|\])/) pending_ignore = 1
      if (code ~ /#\[cfg\(/) {
        if (has_cfg_gate(code)) pending_cfg = 1
      }
      if (code ~ /#\[test\]/) {
        pending_test = 1
        test_where = FILENAME ":" FNR
      }
      if (pending_test) {
        if (match(code, /fn[ \t]+[A-Za-z0-9_]+/)) {
          name = substr(code, RSTART, RLENGTH)
          sub(/^fn[ \t]+/, "", name)
          gated = 0
          if (pending_cfg || file_gated || gated_open > 0) gated = 1
          print name "\t" test_where "\t" (pending_ignore ? 1 : 0) "\t" gated
          pending_test = 0
          pending_ignore = 0
          pending_cfg = 0
        } else if (code !~ /^[ \t]*$/ && code !~ /^[ \t]*#\[/) {
          print "check-wasm-parity-items: #[test] at " test_where " is not followed by a fn" > "/dev/stderr"
          failed = 1
          pending_test = 0
        }
      }
      # 游离的 #[ignore]（贴在非 #[test] 的 fn / 语句上）不向后污染下一个用例：不在 pending_test 状态
      # 遇到 fn 或语句结束就复位 pending_ignore（minor 3）。
      if (!pending_test) {
        if (code ~ /fn[ \t]+[A-Za-z0-9_]+/) pending_ignore = 0
        if (code ~ /;/) pending_ignore = 0
      }
      if (code ~ /;/ && code !~ /\{/) pending_cfg = 0
      n = length(code)
      for (i = 1; i <= n; i++) {
        ch = substr(code, i, 1)
        if (ch == "{") {
          depth++
          scope_gate[depth] = pending_cfg ? 1 : 0
          if (scope_gate[depth]) gated_open++
          pending_cfg = 0
        } else if (ch == "}") {
          if (depth > 0) {
            if (scope_gate[depth]) gated_open--
            delete scope_gate[depth]
            depth--
          }
        }
      }
    }
    END {
      if (pending_test) {
        print "check-wasm-parity-items: #[test] at " test_where " has no fn before EOF" > "/dev/stderr"
        failed = 1
      }
      if (failed) exit 1
    }
  '
); then
  echo 'check-wasm-parity-items 失败：有 #[test] 后面抽不到 fn（用例名抽取不完整，不判缺项）'
  exit 1
fi

# 3. 把用例按「正常 / #[ignore] / #[cfg 关掉」分三份（用例名<开头> + 位置）。
normal_tests=$(printf '%s\n' "$records" | awk -F'\t' '$3==0 && $4==0 {print $1}')
ignored_tests=$(printf '%s\n' "$records" | awk -F'\t' '$3==1 {print $1 "\t" $2}')
gated_tests=$(printf '%s\n' "$records" | awk -F'\t' '$4==1 && $3==0 {print $1 "\t" $2}')

# 账本表格行解析失败（列数不足 8 / 行被截断）不静默跳过：逐行报「文件:行」并计入失败。
bad_count=0
while IFS=$'\t' read -r badrow where reason; do
  [ -n "${where:-}" ] || continue
  bad_count=$((bad_count + 1))
  echo "FAIL  账本行解析失败（$where）：${badrow:-（首列不是 W-<nn>）} —— $reason"
done <<< "$bad_rows"

# 按用例名去重（minor 4）：同一条 ignore / cfg 用例被多行引用同一前缀时只打印一次、只计数一条。
declare -A seen_ignored=()
declare -A seen_gated=()

total=0
hit=0
missing=0
invalid=0
ignored_hits=0
excluded_count=0
ordered=$(printf '%s\n' "$rows" | sort -t $'\t' -k1,1)

while IFS=$'\t' read -r row disposition judge ids; do
  [ -n "${row:-}" ] || continue
  total=$((total + 1))
  # 该行要求的具名用例前缀：有 W-M4 编号 → 每个编号一个前缀（w_m4_<nn>_）；
  # 边界行（处置含「不可表达」且判定以「无」开头）→ 按行号（w_<nn>_）；其余抽不到编号直接红。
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
  elif printf '%s' "$disposition" | grep -q '不可表达' && printf '%s' "$judge" | grep -q '^无'; then
    prefix=$(printf '%s' "$row" | tr 'A-Z' 'a-z' | sed -e 's/-/_/g')_
    prefixes=" $prefix"
  else
    invalid=$((invalid + 1))
    missing=$((missing + 1))
    echo "FAIL  $row：判定列抽不到 W-M4 编号，且不是「不可表达」边界行（处置列：$disposition；判定列原文：$judge）—— 不回退到行号前缀"
    continue
  fi

  row_missing=""
  matched_all=""
  for prefix in $prefixes; do
    matched=$(printf '%s\n' "$normal_tests" | grep "^${prefix}" || true)
    ign=$(printf '%s\n' "$ignored_tests" | awk -F'\t' -v pre="$prefix" 'index($1, pre) == 1 {print $1 "\t" $2}')
    if [ -n "$ign" ]; then
      while IFS=$'\t' read -r nm wh; do
        [ -n "${nm:-}" ] || continue
        if [ -n "${seen_ignored[$nm]:-}" ]; then
          continue
        fi
        seen_ignored["$nm"]=1
        ignored_hits=$((ignored_hits + 1))
        echo "IGNORE $nm（$wh）—— #[ignore] 用例不算命中（首次命中前缀 $prefix；同名只报一次）"
      done <<< "$ign"
      # 被 ignore 匹配到的前缀一律不算命中（即使另有正常用例）：该行计入缺项，门禁判红。
      row_missing="$row_missing $prefix(ignore)"
    elif [ -n "$matched" ]; then
      matched_all="$matched_all $(printf '%s' "$matched" | tr '\n' ' ')"
    else
      row_missing="$row_missing $prefix"
    fi
    gat=$(printf '%s\n' "$gated_tests" | awk -F'\t' -v pre="$prefix" 'index($1, pre) == 1 {print $1 "\t" $2}')
    if [ -n "$gat" ]; then
      while IFS=$'\t' read -r nm wh; do
        [ -n "${nm:-}" ] || continue
        if [ -n "${seen_gated[$nm]:-}" ]; then
          continue
        fi
        seen_gated["$nm"]=1
        excluded_count=$((excluded_count + 1))
        echo "EXCLUDED $nm（$wh）—— #[cfg(...)] 包住 / 关掉，不算命中（首次命中前缀 $prefix；同名只报一次）"
      done <<< "$gat"
    fi
  done

  if [ -n "$row_missing" ]; then
    missing=$((missing + 1))
    echo "MISS  $row：缺具名用例前缀${row_missing}（crates/ 里没有会跑的对应 #[test]）"
  else
    hit=$((hit + 1))
    echo "PASS  $row →${matched_all}"
  fi
done <<< "$ordered"

# 账本行数硬断言：方案 §10.1 是 W-01–W-17 共 17 行（整行被删 / 行尾竖线没了都判红，并写明缺哪几行）。
expected_rows=""
for n in {01..17}; do expected_rows="$expected_rows W-$n"; done
actual_ids=$(printf '%s\n' "$rows" | awk '{print $1}')
missing_rows=""
dups=""
for e in $expected_rows; do
  c=$(printf '%s\n' "$actual_ids" | grep -cx "$e" || true)
  if [ "${c:-0}" -eq 0 ]; then
    missing_rows="$missing_rows $e"
  elif [ "${c:-0}" -gt 1 ]; then
    dups="$dups $e"
  fi
done
unexpected_rows=$(for a in $actual_ids; do case " $expected_rows " in *" $a "*) ;; *) printf '%s ' "$a";; esac; done)
missing_rows=${missing_rows# }
dups=${dups# }
unexpected_rows=${unexpected_rows% }

echo
echo "# 结果：W 行 $total / 有具名用例 $hit / 缺项 $missing"
echo "# 账本行数：解析出 $total 行 / 期望 17 行（缺:${missing_rows:-无} 重复:${dups:-无} 表外:${unexpected_rows:-无} 解析失败:$bad_count 行）"
echo "# 用例面：正常命中 $hit 行 / #[ignore] 命中 $ignored_hits 条 / #[cfg] 排除 $excluded_count 条 / 账本无效行 $invalid"
if [ "$total" -eq 0 ]; then
  echo 'check-wasm-parity-items 失败：一条 W 行都没从 docs/parity.md §10 抽到（文档结构变了？）'
  exit 1
fi
if [ "$bad_count" -ne 0 ]; then
  echo "check-wasm-parity-items 失败：$bad_count 行账本表格行没解析出来（列数不足 / 行被截断，见上面的 FAIL 行）"
  exit 1
fi
if [ "$total" -ne 17 ] || [ -n "$missing_rows" ] || [ -n "$dups" ] || [ -n "$unexpected_rows" ]; then
  echo "check-wasm-parity-items 失败：账本行数 $total ≠ 17（方案 §10.1 的 W-01–W-17 必须全在且各一行）：缺 [${missing_rows:-无}]、重复 [${dups:-无}]、表外 [${unexpected_rows:-无}]；少了行也看上面的 FAIL 账本行解析失败（有没有行没解析出来）"
  exit 1
fi
if [ "$invalid" -ne 0 ]; then
  echo "check-wasm-parity-items 失败：$invalid 行判定列抽不到 W-M4 编号且不是「不可表达」边界行（账本写坏了，不回退到行号前缀）"
  exit 1
fi
if [ "$ignored_hits" -ne 0 ]; then
  echo "check-wasm-parity-items 失败：$ignored_hits 条 #[ignore] 用例命中了被要求的前缀（被 ignore 的用例不执行，不算命中）"
  exit 1
fi
if [ "$missing" -ne 0 ]; then
  echo "check-wasm-parity-items 失败：缺项 $missing 个"
  exit 1
fi
echo 'check-wasm-parity-items 通过'
exit 0
