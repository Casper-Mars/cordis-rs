#!/usr/bin/env bash
# 测试分批覆盖守卫 + CI 测试矩阵生成：bash scripts/check-test-shards.sh [check|matrix]
#
# 背景：CI 的 `test`（build + test）job 按 crate 组拆成矩阵批次，**每批一个独立 runner**（独立
# checkout、独立 target / 工作区，互不共享），并行跑。**批次表的唯一来源是本脚本顶部的 BATCH_* 表**：
# `.github/workflows/ci.yml` 的 `test-shards` job 用 `matrix` 子命令把它输出成 `strategy.matrix`，
# `test` job 的每个批次就按矩阵里的 `packages_flag` / `extra_flags` 跑 build + test：
#
#   cargo build <该批的 -p ...> <extra_flags>
#   cargo test  <该批的 -p ...> <extra_flags>
#
# 每批都是 `cargo test -p ...`（不带 `--lib` / `--tests` / `--no-run` 之类），单测 + 集成测试 +
# doctest 一起跑；`#[ignore]` 不增不减。
#
# 用法：
#   bash scripts/check-test-shards.sh check    # 覆盖守卫（红则 exit 1，逐条 PASS / FAIL 行见输出）
#   bash scripts/check-test-shards.sh matrix   # 打印 GitHub Actions 的 strategy.matrix（compact JSON）
#
# 依赖口径：bash 4+（`declare -A` / `mapfile`）与 coreutils（awk / grep / sort / sed / tr / diff）；
# 不需要 python3、不需要联网。macOS 自带的 bash 3.2 会在脚本开头被版本检查拦下（给明确红，不静默
# 跑到 declare -A 才炸）。PATH 里有 cargo 时（CI 的 lint job、项目容器 `dsh-cordis-rs-dev`）额外跑一次
# `cargo metadata --no-deps` 交叉核对 workspace 成员集合。项目容器里跑法（容器没有 python3，也不需要）：
#   docker exec -w /work/.worktrees/cordis-rs-<任务号> dsh-cordis-rs-dev bash scripts/check-test-shards.sh check
#
# 维护须知（有意的 fail-loud，不是误红）：本脚本把 ci.yml 里 test / test-shards / lint / wasm 四个 job 的
# step 结构、job / strategy / step 的键白名单与 action 版本**整行锁死**（判据 10–13），并逐字核 `matrix`
# 的输出（判据 9）。常规维护要改这些 job 的步结构 / action 版本（如升 actions/checkout）/ 调 job 键
# （如给 lint 加 continue-on-error）时，**必须同步改本脚本里对应的期望行** —— 报错会点名是哪一步 / 哪条
# 不达标，不要当成误红绕过；只改 ci.yml 而不同步脚本会直接红。
#
# 守卫判据（任一条不满足即红 exit 1）：
#   1. workspace 成员：根 `Cargo.toml` 的 `[workspace].members` 必须把成员路径**写全**（出现 glob 直接红，
#      不展开不猜）、目录里有 `Cargo.toml`、读得到 `[package].name`、成员不重复；
#   2. 批次表齐整：BATCH_ORDER 与三张表（PACKAGES / LABELS / FLAGS）逐一对上、每批至少一个包；
#   3. 批次里的包名都是 workspace 成员（拼错 / 改名后残留 → 红）；
#   4. 同一个包不出现在两个批次里（每个 crate 的测试在 test 矩阵里只归一个批次）；
#   5. 排除项合法（「已由别的 job 覆盖」的包）：covered_by 的 job 块在 ci.yml 里存在、该 job 块里有整行
#      `        run: cargo test -p <包>` 的步、且**至少一条覆盖步不挂 `if:`**（条件一不满足整步就被
#      跳过 = 没有无条件覆盖，红）；reason 非空；被排除的包是成员、且没同时出现在批次里；
#   6. extra_flags 白名单：只允许空串或 `--features wasm`，且只允许在 `runtime` 批（补回 workspace 级
#      feature 统一：`tests/wasm_smoke.rs` 的文件内门是 `#![cfg(all(feature = "wasm", feature = "std-fs"))]`）；
#   7. 覆盖完整：批次并集 ∪ 排除项 = workspace 成员全集（缺哪个成员就点名哪个并红 —— 新 crate 进
#      workspace 忘了加批次 → CI 红，不静默漏测）；
#   8. cargo metadata 交叉核对（PATH 里有 cargo 时）：`workspace_members` 的路径集合 == 根 Cargo.toml
#      解析出的成员路径集合，不一致就红（防止 members 用 glob / 解析看漏）；
#   9. matrix 产物自核：check 会跑一次 `matrix` 子命令，把输出逐项对照批次表 —— include 项数 == 批次数、
#      每个批次的 `batch` / `label` / `packages_flag`（= `-p <按批次表拼>`）/ `extra_flags`（只允许空串或
#      `--features wasm`）**逐字相等**，且输出里不许出现 `--no-run` / `--exclude` / `--skip` / `--lib` /
#      `--tests` / `--doc` / `--bins`（堵住「矩阵生成侧被塞跳测试开关」的口子）；
#   10. ci.yml 的 test 接线（**整行精确匹配**，不是子串存在性）：
#        · test job 块（`^  test:` 到下一个同级 job）的 job 级键只允许 name / needs / runs-on / steps /
#          strategy（多 `if:` / `continue-on-error:` 之类 → 红），strategy 只有 fail-fast: false 与
#          matrix: ${{ fromJSON(needs.test-shards.outputs.matrix) }} 两条；
#        · test job 的步恰 4 个，每步键只允许 uses / name / run（在步上挂 `if:` / `continue-on-error:` /
#          `env:` / `shell:` 等 → 红），每步代码行数恰 1 / 4 / 2 / 2；
#        · 两条 run 行整行（含缩进）必须分别是 `        run: cargo build ${{ matrix.packages_flag }} ${{ matrix.extra_flags }}`
#          与 `        run: cargo test ${{ matrix.packages_flag }} ${{ matrix.extra_flags }}`，各出现**恰 1 次**；
#          test job 块里 `^        run:` 行总数恰 3（toolchain 的 run: | + build + test）——
#          追加 `--no-run` / `--exclude` / `-- --skip` 会让整行不再相等，挂 `if: false` /
#          `continue-on-error: true` 会让键白名单 / 代码行数不达标，这些注入全部红；
#        · test-shards job 块：步数 2、步键在白名单、`matrix="$(bash scripts/check-test-shards.sh matrix)"` 与
#          `echo "matrix=$matrix" >> "$GITHUB_OUTPUT"` 各恰 1 行、`matrix: ${{ steps.shards.outputs.matrix }}`
#          恰 1 行（矩阵来自本脚本，不是写死在 workflow 里）；
#   11. lint job：**job 级键只允许 name / runs-on / steps**（job 级挂 `if:` / `continue-on-error:` 会让守卫
#       红但 job 判绿 = 绕过，判红）；守卫那一步整行 `        run: bash scripts/check-test-shards.sh check`
#       恰 1 次、步键只允许 name / run、代码行数恰 2（挂 `if: false` / `continue-on-error` → 红）；
#   12. wasm job 的 cordis-wasm 覆盖（提交 fixture 的校验面不因分批收窄）：
#        · 恰 2 条整行 `        run: cargo test -p cordis-wasm` 的步：一条带
#          `          CORDIS_WASM_FIXTURE_DIR: ${{ runner.temp }}/wasm-fixtures` +
#          `        if: steps.target.outputs.available == 'true'`（刚构建的 guest 产物，与原 wasm job 相同），
#          一条**不设**该 env、**不挂 if**（仓库提交的 fixture，始终跑 —— 等价于原 test job 的
#          `cargo test --workspace` 用提交 fixture 跑的那遍）；
#        · wasm job 里 `CORDIS_WASM_FIXTURE_DIR` 恰 1 处；两条 cordis-wasm 步的键只允许 name / if / env / run。
set -uo pipefail

# bash 版本检查（declare -A / mapfile 要 bash 4+）：先给明确红，不等到 declare 那行才炸。
if [ "${BASH_VERSINFO[0]:-0}" -lt 4 ]; then
  echo "FAIL 本脚本需要 bash 4+（用了 declare -A / mapfile），当前 bash 是 ${BASH_VERSION:-未知}；macOS 自带的 bash 3.2 请改用 bash 5（如 brew install bash，然后 bash scripts/check-test-shards.sh check）或走 CI 的 lint job"
  exit 1
fi

cd "$(dirname "$0")/.." || exit 1
ci='.github/workflows/ci.yml'

# ── 批次表（唯一来源）──────────────────────────────────────────────────────────────
# BATCH_PACKAGES：该批跑哪些 workspace 成员（`cargo test -p <包> ...`，全部测试 + doctest）。
# BATCH_LABELS  ：矩阵 job 名里可见的人话标签（M5 批一眼能认出是 M5 那一层）。
# BATCH_FLAGS   ：额外的 cargo 参数（只允许空串或 `--features wasm`，只有 runtime 批用）。
declare -A BATCH_PACKAGES=(
  [core]="cordis-core cordis-core-macros cordis-loader"
  [dsh-core]="dsh-core"
  [plugins]="cordis-plugin-logger-console cordis-plugin-timer cordis-plugin-group cordis-plugin-include cordis-plugin-hmr"
  [runtime]="cordis-runtime"
  [m5]="cordis-plugin-store rscordis"
)
declare -A BATCH_LABELS=(
  [core]="core + loader：cordis-core + cordis-core-macros + cordis-loader"
  [dsh-core]="dsh-core：P1 会话定义层"
  [plugins]="插件包：logger-console + timer + group + include + hmr"
  [runtime]="runtime：cordis-runtime --features wasm"
  [m5]="M5 数据层 + CLI / 宿主：cordis-plugin-store + rscordis"
)
declare -A BATCH_FLAGS=(
  [core]=""
  [dsh-core]=""
  [plugins]=""
  [runtime]="--features wasm"
  [m5]=""
)
BATCH_ORDER=(core dsh-core plugins runtime m5)

# ── 「已由别的 job 覆盖」的排除项（不进 test 矩阵的批次）────────────────────────────
# 键 = 被排除的包；值是覆盖它的 job（必须在 ci.yml 里有这个 job 块）与理由（必须非空）。
declare -A EXCLUDED_COVERED_BY=(
  [cordis-wasm]="wasm"
)
declare -A EXCLUDED_REASON=(
  [cordis-wasm]="cordis-wasm 的用例由 wasm job 覆盖：两条 cargo test -p cordis-wasm 步 —— 一条不设 CORDIS_WASM_FIXTURE_DIR、不挂 if（仓库提交的 fixture，始终跑；等价于原 test job 的 cargo test --workspace 用提交 fixture 跑的那遍），一条设 CORDIS_WASM_FIXTURE_DIR（刚构建的 guest 产物，target 可用时才跑，与原 wasm job 相同）。所以提交 fixture 的校验面没有因分批收窄，test 矩阵不再重复跑它"
)
EXCLUDED_ORDER=(cordis-wasm)

pass=0
fail=0
ok() { echo "PASS $*"; pass=$((pass + 1)); }
ng() { echo "FAIL $*"; fail=$((fail + 1)); }

usage() {
  echo "用法：bash scripts/check-test-shards.sh check|matrix"
  echo "  check   测试分批覆盖守卫（批次表 ↔ workspace 成员 ↔ ci.yml 的 job 结构；红则 exit 1）"
  echo "  matrix  打印 GitHub Actions 的 strategy.matrix（compact JSON，一个批次一个 include 项）"
}

# 打印矩阵：一个批次一个 include 项 {batch, label, packages_flag, extra_flags}。
cmd_matrix() {
  local b first=1 pkgs label flags pflag
  printf '{"include":['
  for b in "${BATCH_ORDER[@]}"; do
    pkgs="${BATCH_PACKAGES[$b]:-}"
    label="${BATCH_LABELS[$b]:-}"
    flags="${BATCH_FLAGS[$b]:-}"
    pflag="-p ${pkgs// / -p }"
    [ "$first" = 1 ] || printf ','
    first=0
    printf '{"batch":"%s","label":"%s","packages_flag":"%s","extra_flags":"%s"}' "$b" "$label" "$pflag" "$flags"
  done
  printf ']}\n'
}

# 取 ci.yml 里某个 job 的块（`^  <job>:` 到下一个同级 job 行之前）。
job_block() {
  local job="$1"
  [ -f "$ci" ] || return 0
  awk -v job="$job" '
    $0 ~ "^  " job ":$" { inb = 1; print; next }
    inb && /^  [A-Za-z0-9_.-]+:/ { exit }
    inb { print }
  ' "$ci"
}

# 取 job 块里的第 N 个 step（1-based；step 起始行是 `      - `）。
job_step() {
  local block="$1" want="$2"
  printf '%s\n' "$block" | awk -v want="$want" '
    /^      - / { n++; if (n == want) { print; inb = 1; next } inb = 0; next }
    inb { print }
  '
}

# job 块里 step 的个数。
job_step_count() {
  printf '%s\n' "$1" | grep -cE '^      - ' || true
}

# job 块里的 job 级键（缩进 4 空格的 `key:`），排序后以空格分隔。
job_keys() {
  printf '%s\n' "$1" | grep -oE '^    [A-Za-z0-9_-]+:' | sed 's/^ *//; s/:$//' | sort | tr '\n' ' '
}

# step 的键（`      - key:` 的 dash 行 + 缩进 8 空格的 `        key:`），排序后以空格分隔。
step_keys() {
  {
    printf '%s\n' "$1" | grep -oE '^      - [A-Za-z0-9_-]+:' | sed 's/^      - //; s/:$//'
    printf '%s\n' "$1" | grep -oE '^        [A-Za-z0-9_-]+:' | sed 's/^ *//; s/:$//'
  } | sort | tr '\n' ' '
}

# step 上是否有某个键（如 if / continue-on-error / env）。
step_has_key() {
  printf '%s\n' "$1" | grep -qE "^        $2:"
}

# 文本里的代码条数（去掉空行与整行注释）。
code_line_count() {
  printf '%s\n' "$1" | grep -vE '^[[:space:]]*(#|$)' | wc -l | tr -d ' '
}

# 整行精确匹配（含缩进；固定字符串）的出现次数。
count_line() {
  printf '%s\n' "$1" | grep -cxF -- "$2" || true
}

# job 块里「run 整行精确等于 $2」的 step 数（$3=uncond 时只数不挂 if 的步）。
step_count_with_run() {
  local block="$1" want="$2" mode="${3:-any}" i st n c=0
  n="$(job_step_count "$block")"
  for ((i = 1; i <= n; i++)); do
    st="$(job_step "$block" "$i")"
    [ "$(count_line "$st" "$want")" -ge 1 ] || continue
    if [ "$mode" = uncond ] && step_has_key "$st" if; then continue; fi
    c=$((c + 1))
  done
  printf '%s' "$c"
}

# 根 Cargo.toml 的 [workspace].members → 成员路径（逐条原文，**不做 glob 展开**；glob 由调用方判红）。
read_member_paths() {
  awk '
    /^members[[:space:]]*=[[:space:]]*\[/ {
      inb = 1; line = $0; sub(/^members[[:space:]]*=[[:space:]]*\[/, "", line)
      if (index(line, "]") > 0) { sub(/\].*/, "", line); print line; inb = 0 } else { print line }
      next
    }
    inb { line = $0; if (index(line, "]") > 0) { sub(/\].*/, "", line); print line; inb = 0 } else { print line } }
  ' Cargo.toml | grep -oE '"[^"]+"' | tr -d '"'
}

# 成员目录 → crate 名（读该成员 Cargo.toml 的 [package].name）。
member_crate_name() {
  awk '
    BEGIN { ins = 0 }
    /^\[package\]/ { ins = 1; next }
    /^\[/ { ins = 0 }
    ins && /^name[[:space:]]*=/ {
      s = $0; sub(/^name[[:space:]]*=[[:space:]]*"/, "", s); sub(/".*/, "", s); print s; exit
    }
  ' "$1/Cargo.toml"
}

cmd_check() {
  local b k p d n s m f seen covered missing unknown dup by why parsed_dirs meta_dirs
  local block st i nsteps members_clean globs dup_members n_run n_uncond strat ns s1 s2 s3 s4
  local tb tj lb wb kk n_two n_env n_plain_uncond has_env total_run
  local actual_matrix n_entries entry n_entry ef tok pkgs
  local -a raw_members member_paths member_names batch_pkgs

  echo "# 测试分批覆盖守卫：scripts/check-test-shards.sh check（批次表 ↔ Cargo.toml workspace members ↔ ci.yml 的 job 结构）"
  echo "# 批次表（唯一来源：本脚本顶部）："
  for b in "${BATCH_ORDER[@]}"; do
    printf '#   %-9s : %s\n' "$b" "${BATCH_PACKAGES[$b]:-（缺）}"
  done
  for p in "${EXCLUDED_ORDER[@]}"; do
    printf '#   [由别的 job 覆盖] %-12s → %s job（%s）\n' "$p" "${EXCLUDED_COVERED_BY[$p]:-?}" "${EXCLUDED_REASON[$p]:-（缺理由）}"
  done
  echo

  # ── 1. workspace 成员（根 Cargo.toml 的 [workspace].members；glob 直接红，不展开不猜）──
  mapfile -t raw_members < <(read_member_paths)
  member_paths=()
  member_names=()
  members_clean=1
  globs=""
  dup_members=""
  if [ "${#raw_members[@]}" -eq 0 ]; then
    ng "根 Cargo.toml 里解析不到 [workspace].members（空集不静默跳过）"
    members_clean=0
  else
    for d in "${raw_members[@]}"; do
      case "$d" in
        *\** | *\?* | *\[*)
          globs="$globs $d"
          members_clean=0
          continue
          ;;
      esac
      if [ ! -f "$d/Cargo.toml" ]; then
        ng "workspace 成员目录 $d 里没有 Cargo.toml"
        members_clean=0
        continue
      fi
      n="$(member_crate_name "$d")"
      if [ -z "$n" ]; then
        ng "workspace 成员 $d 的 Cargo.toml 里读不到 [package].name"
        members_clean=0
        continue
      fi
      seen=0
      for m in "${member_names[@]}"; do [ "$m" = "$n" ] && seen=1; done
      if [ "$seen" = 1 ]; then
        dup_members="$dup_members $n"
        members_clean=0
        continue
      fi
      member_paths+=("$d")
      member_names+=("$n")
    done
    if [ -n "$globs" ]; then
      ng "根 Cargo.toml 的 [workspace].members 里出现 glob（$globs）：本守卫不展开 glob、也不猜，请把成员路径写全（crates/<名字>）"
    fi
    if [ -n "$dup_members" ]; then
      ng "根 Cargo.toml 的 [workspace].members 里有重复成员：$dup_members"
    fi
    if [ "$members_clean" = 1 ]; then
      ok "根 Cargo.toml 的 [workspace].members 解析：${#member_names[@]} 个成员（路径写全、无 glob、无重复）"
    fi
  fi
  is_member() {
    local x="$1" mm
    for mm in "${member_names[@]}"; do [ "$mm" = "$x" ] && return 0; done
    return 1
  }

  # ── 2. 批次表齐整 ──
  f=""
  if [ "${#BATCH_ORDER[@]}" -eq 0 ]; then
    f="$f BATCH_ORDER 为空（批次表没定义）;"
  fi
  for b in "${BATCH_ORDER[@]}"; do
    [ -n "${BATCH_PACKAGES[$b]+x}" ] || f="$f 批次 $b 缺 BATCH_PACKAGES;"
    [ -n "${BATCH_LABELS[$b]+x}" ] || f="$f 批次 $b 缺 BATCH_LABELS;"
    [ -n "${BATCH_FLAGS[$b]+x}" ] || f="$f 批次 $b 缺 BATCH_FLAGS;"
    [ -n "${BATCH_PACKAGES[$b]:-}" ] || f="$f 批次 $b 的 BATCH_PACKAGES 为空;"
    [ -n "${BATCH_LABELS[$b]:-}" ] || f="$f 批次 $b 的 BATCH_LABELS 为空;"
  done
  for k in "${!BATCH_PACKAGES[@]}"; do
    seen=0
    for b in "${BATCH_ORDER[@]}"; do [ "$b" = "$k" ] && seen=1; done
    [ "$seen" = 1 ] || f="$f BATCH_PACKAGES 里的批次 $k 不在 BATCH_ORDER 里（matrix 不会输出它）;"
  done
  for k in "${!BATCH_LABELS[@]}"; do
    seen=0
    for b in "${BATCH_ORDER[@]}"; do [ "$b" = "$k" ] && seen=1; done
    [ "$seen" = 1 ] || f="$f BATCH_LABELS 里的批次 $k 不在 BATCH_ORDER 里;"
  done
  for k in "${!BATCH_FLAGS[@]}"; do
    seen=0
    for b in "${BATCH_ORDER[@]}"; do [ "$b" = "$k" ] && seen=1; done
    [ "$seen" = 1 ] || f="$f BATCH_FLAGS 里的批次 $k 不在 BATCH_ORDER 里;"
  done
  if [ -z "$f" ]; then
    ok "批次表齐整：${#BATCH_ORDER[@]} 个批次（${BATCH_ORDER[*]}），PACKAGES / LABELS / FLAGS 三张表一一对上、每批至少一个包"
  else
    ng "批次表不齐整：$f"
  fi

  # ── 3. 批次里的包都是 workspace 成员 + 4. 不重包 ──
  batch_pkgs=()
  unknown=""
  dup=""
  for b in "${BATCH_ORDER[@]}"; do
    for p in ${BATCH_PACKAGES[$b]:-}; do
      is_member "$p" || unknown="$unknown $p(批次 $b)"
      for s in "${batch_pkgs[@]}"; do [ "$s" = "$p" ] && dup="$dup $p"; done
      batch_pkgs+=("$p")
    done
  done
  if [ -z "$unknown" ]; then
    ok "批次里的 ${#batch_pkgs[@]} 个包名都是 workspace 成员"
  else
    ng "批次里有不是 workspace 成员的包名：$unknown"
  fi
  if [ -z "$dup" ]; then
    ok "没有包出现在两个批次里（每个 crate 的测试在 test 矩阵里只归一个批次）"
  else
    ng "有包出现在两个批次里（会重复跑）：$dup"
  fi

  # ── 5. extra_flags 白名单 ──
  f=""
  for b in "${BATCH_ORDER[@]}"; do
    case "${BATCH_FLAGS[$b]:-}" in
      "") ;;
      "--features wasm")
        [ "$b" = "runtime" ] || f="$f 批次 $b 带了 --features wasm（只有 runtime 批允许）;"
        ;;
      *) f="$f 批次 $b 的 extra_flags 不在白名单里（${BATCH_FLAGS[$b]}）—— 不许塞 --no-run / --lib / --tests / --doc / --exclude / --skip 之类跳测试的开关;" ;;
    esac
  done
  if [ -z "$f" ]; then
    ok "extra_flags 白名单：只有 runtime 批带 --features wasm（补回 workspace 级 feature 统一：tests/wasm_smoke.rs 的文件内门 #![cfg(all(feature = \"wasm\", feature = \"std-fs\"))] 要它才编）"
  else
    ng "extra_flags 不合法：$f"
  fi

  # ── 6. 排除项合法（covered_by job 块里真有整行命令、至少一条不挂 if）──
  f=""
  for p in "${EXCLUDED_ORDER[@]}"; do
    is_member "$p" || f="$f 被排除的 $p 不是 workspace 成员;"
    for s in "${batch_pkgs[@]}"; do [ "$s" = "$p" ] && f="$f 被排除的 $p 同时出现在批次里（要么排除、要么跑，不许两头占）;"; done
    by="${EXCLUDED_COVERED_BY[$p]:-}"
    why="${EXCLUDED_REASON[$p]:-}"
    [ -n "$by" ] || f="$f 排除项 $p 没写 covered_by;"
    [ -n "$why" ] || f="$f 排除项 $p 没写 reason（理由非空才算数）;"
    if [ -n "$by" ]; then
      block="$(job_block "$by")"
      if [ -z "$block" ]; then
        f="$f 排除项 $p 的 covered_by=[$by] 在 ci.yml 里没有对应的 job 块;"
      else
        n_run="$(step_count_with_run "$block" "        run: cargo test -p $p")"
        n_uncond="$(step_count_with_run "$block" "        run: cargo test -p $p" uncond)"
        [ "$n_run" -ge 1 ] || f="$f covered_by=[$by] 的 job 块里没有整行「        run: cargo test -p $p」的 step;"
        [ "$n_uncond" -ge 1 ] || f="$f covered_by=[$by] 的 job 块里没有不挂 if 的「run: cargo test -p $p」step（条件不满足整步就被跳过 = 没有无条件覆盖）;"
      fi
    fi
  done
  for k in "${!EXCLUDED_COVERED_BY[@]}"; do
    seen=0
    for p in "${EXCLUDED_ORDER[@]}"; do [ "$p" = "$k" ] && seen=1; done
    [ "$seen" = 1 ] || f="$f EXCLUDED_COVERED_BY 里的 $k 不在 EXCLUDED_ORDER 里（不会被检查也不会被减掉）;"
  done
  for k in "${!EXCLUDED_REASON[@]}"; do
    seen=0
    for p in "${EXCLUDED_ORDER[@]}"; do [ "$p" = "$k" ] && seen=1; done
    [ "$seen" = 1 ] || f="$f EXCLUDED_REASON 里的 $k 不在 EXCLUDED_ORDER 里;"
  done
  if [ -z "$f" ]; then
    ok "排除项合法：${EXCLUDED_ORDER[*]} 的 covered_by job 块在 ci.yml 里存在、块里有整行「run: cargo test -p <包>」且至少一条不挂 if；reason 非空"
  else
    ng "排除项不合法：$f"
  fi

  # ── 7. 覆盖完整：批次并集 ∪ 排除项 == workspace 成员 ──
  missing=""
  for m in "${member_names[@]}"; do
    covered=0
    for s in "${batch_pkgs[@]}"; do [ "$s" = "$m" ] && covered=1; done
    for s in "${EXCLUDED_ORDER[@]}"; do [ "$s" = "$m" ] && covered=1; done
    [ "$covered" = 1 ] || missing="$missing $m"
  done
  if [ -z "$missing" ]; then
    ok "覆盖完整：批次并集 ${#batch_pkgs[@]} 个 + 排除项 ${#EXCLUDED_ORDER[@]} 个 = workspace members ${#member_names[@]} 个（${member_names[*]}）"
  else
    ng "覆盖漏了 workspace 成员：$missing —— 新 crate 进 workspace 必须加进批次（或写进排除项并写清 covered_by + reason）"
  fi

  # ── 8. cargo metadata 交叉核对（PATH 里有 cargo 时）──
  if command -v cargo >/dev/null 2>&1; then
    parsed_dirs=""
    for d in "${member_paths[@]}"; do
      parsed_dirs="$parsed_dirs$((cd "$d" 2>/dev/null && pwd -P) || echo "$d")
"
    done
    parsed_dirs="$(printf '%s' "$parsed_dirs" | sort)"
    meta_dirs="$(cargo metadata --no-deps --format-version 1 2>/dev/null | grep -oE '"workspace_members":\[[^]]*\]' | grep -oE 'file://[^"#]+' | sed 's|^file://||' | sort)"
    if [ -z "$meta_dirs" ]; then
      ng "cargo metadata --no-deps --format-version 1 失败或输出里抽不到 workspace_members（交叉核对跑不起来 / 变空）"
    elif [ "$parsed_dirs" = "$meta_dirs" ]; then
      ok "cargo metadata --no-deps 的 workspace_members（$(printf '%s\n' "$meta_dirs" | grep -c .) 个成员路径）与根 Cargo.toml members 解析结果一致"
    else
      ng "根 Cargo.toml members 解析结果与 cargo metadata 的 workspace_members 不一致（解析器漏了成员 / members 写了 glob？）："
      diff <(printf '%s\n' "$parsed_dirs") <(printf '%s\n' "$meta_dirs") | sed 's/^/    /' || true
    fi
  else
    echo "INFO PATH 里没有 cargo：跳过 cargo metadata 交叉核对（成员集合来自根 Cargo.toml 的 [workspace].members，不影响覆盖判定）"
  fi

  # ── 9. matrix 产物自核（cmd_matrix 的输出 == 批次表拼出来的期望；堵住矩阵生成侧被塞跳测试开关）──
  actual_matrix="$(cmd_matrix)"
  f=""
  n_entries="$(printf '%s\n' "$actual_matrix" | grep -o '"batch":"' | wc -l | tr -d ' ')"
  [ "$n_entries" -eq "${#BATCH_ORDER[@]}" ] || f="$f matrix 的 include 项数不是 ${#BATCH_ORDER[@]}（实际 $n_entries）;"
  for b in "${BATCH_ORDER[@]}"; do
    pkgs="${BATCH_PACKAGES[$b]:-}"
    pflag="-p ${pkgs// / -p }"
    ef="${BATCH_FLAGS[$b]:-}"
    case "$ef" in
      "" | "--features wasm") ;;
      *) f="$f 批次 $b 的 extra_flags 不在 {\"\", \"--features wasm\"} 里（实际「$ef」）;" ;;
    esac
    entry="{\"batch\":\"$b\",\"label\":\"${BATCH_LABELS[$b]:-}\",\"packages_flag\":\"$pflag\",\"extra_flags\":\"$ef\"}"
    n_entry="$(printf '%s\n' "$actual_matrix" | grep -oF -- "$entry" | wc -l | tr -d ' ')"
    [ "$n_entry" -eq 1 ] || f="$f 批次 $b 的 matrix 项不是期望值（batch / label / packages_flag「$pflag」/ extra_flags「$ef」，实际出现 $n_entry 次）;"
  done
  for tok in --no-run --exclude --skip --lib --tests --doc --bins; do
    if printf '%s\n' "$actual_matrix" | grep -qF -- "$tok"; then
      f="$f matrix 输出里出现了被禁的开关 $tok;"
    fi
  done
  if [ -z "$f" ]; then
    ok "matrix 产物自核：cmd_matrix 输出的 ${#BATCH_ORDER[@]} 个 include 项逐项等于批次表（batch / label / packages_flag / extra_flags；extra_flags 只空串或 --features wasm），无 --no-run / --exclude / --skip 等开关"
  else
    ng "matrix 产物不达标：$f"
  fi

  # ── 10. ci.yml 的 test-shards job（矩阵由本脚本生成）──
  tb="$(job_block test-shards)"
  if [ -z "$tb" ]; then
    ng "ci.yml 里没有 job 块 test-shards（矩阵不是由本脚本生成的）"
  else
    f=""
    [ "$(job_keys "$tb")" = "name outputs runs-on steps " ] || f="$f test-shards 的 job 级键不是 name/outputs/runs-on/steps（实际：$(job_keys "$tb")）;"
    [ "$(job_step_count "$tb")" -eq 2 ] || f="$f test-shards 的步数不是 2（实际 $(job_step_count "$tb")）;"
    [ "$(count_line "$tb" '      matrix: ${{ steps.shards.outputs.matrix }}')" -eq 1 ] || f="$f test-shards 的 outputs.matrix 不是整行「      matrix: steps.shards.outputs.matrix」;"
    [ "$(count_line "$tb" '          matrix="$(bash scripts/check-test-shards.sh matrix)"')" -eq 1 ] || f="$f test-shards 里没有生成矩阵的那行 matrix=\"$(bash scripts/check-test-shards.sh matrix)\"（恰 1 次）;"
    [ "$(count_line "$tb" '          echo "matrix=$matrix" >> "$GITHUB_OUTPUT"')" -eq 1 ] || f="$f test-shards 没把矩阵写进 GITHUB_OUTPUT（恰 1 行）;"
    st="$(job_step "$tb" 1)"
    kk="$(step_keys "$st")"
    [ "$kk" = "uses " ] || f="$f test-shards 第 1 步的键是「$kk」（应为 uses）;"
    st="$(job_step "$tb" 2)"
    kk="$(step_keys "$st")"
    [ "$kk" = "id name run " ] || f="$f test-shards 第 2 步的键是「$kk」（应为 id/name/run，不许 if / continue-on-error）;"
    [ "$(code_line_count "$st")" -eq 6 ] || f="$f test-shards 第 2 步的代码行数不是 6（实际 $(code_line_count "$st")）;"
    [ "$(count_line "$st" '      - name: bash scripts/check-test-shards.sh matrix')" -eq 1 ] || f="$f test-shards 第 2 步的 name 不是整行「      - name: bash scripts/check-test-shards.sh matrix」;"
    if [ -z "$f" ]; then
      ok "ci.yml 的 test-shards job：矩阵由本脚本生成（bash scripts/check-test-shards.sh matrix → outputs.matrix → fromJSON），步键只有 uses/name/id/run、无 if / continue-on-error"
    else
      ng "ci.yml 的 test-shards job 不达标：$f"
    fi
  fi

  # ── 11. ci.yml 的 test job 结构（整行精确匹配 + 键白名单）──
  tj="$(job_block test)"
  if [ -z "$tj" ]; then
    ng "ci.yml 里没有 job 块 test"
  else
    f=""
    [ "$(job_keys "$tj")" = "name needs runs-on steps strategy " ] || f="$f test 的 job 级键不是 name/needs/runs-on/steps/strategy（实际：$(job_keys "$tj")；if / continue-on-error 之类不允许）;"
    [ "$(count_line "$tj" '    needs: test-shards')" -eq 1 ] || f="$f test 的 needs 不是整行「    needs: test-shards」;"
    [ "$(count_line "$tj" '    runs-on: ubuntu-latest')" -eq 1 ] || f="$f test 的 runs-on 不是整行「    runs-on: ubuntu-latest」;"
    [ "$(count_line "$tj" '    name: build + test（${{ matrix.label }}）')" -eq 1 ] || f="$f test 的 name 不是整行 build + test（matrix.label）;"
    strat="$(printf '%s\n' "$tj" | awk '/^    strategy:/ { x = 1; next } /^    [a-z]/ { x = 0 } x')"
    [ "$(printf '%s\n' "$strat" | grep -oE '^      [A-Za-z0-9_-]+:' | sed 's/^ *//; s/:$//' | sort | tr '\n' ' ')" = "fail-fast matrix " ] || f="$f test 的 strategy 下不是 fail-fast / matrix 两条;"
    [ "$(count_line "$strat" '      fail-fast: false')" -eq 1 ] || f="$f test 的 strategy.fail-fast 不是整行「      fail-fast: false」;"
    [ "$(count_line "$strat" '      matrix: ${{ fromJSON(needs.test-shards.outputs.matrix) }}')" -eq 1 ] || f="$f test 的 strategy.matrix 不是整行 fromJSON(needs.test-shards.outputs.matrix);"
    ns="$(job_step_count "$tj")"
    [ "$ns" -eq 4 ] || f="$f test 的步数不是 4（实际 $ns）—— 多/少一步都会让覆盖变形;"
    s1="$(job_step "$tj" 1)"
    s2="$(job_step "$tj" 2)"
    s3="$(job_step "$tj" 3)"
    s4="$(job_step "$tj" 4)"
    { [ "$(step_keys "$s1")" = "uses " ] && [ "$(code_line_count "$s1")" -eq 1 ] && [ "$(count_line "$s1" '      - uses: actions/checkout@v4')" -eq 1 ]; } || f="$f test 第 1 步不是整行「      - uses: actions/checkout@v4」;"
    { [ "$(step_keys "$s2")" = "name run " ] && [ "$(code_line_count "$s2")" -eq 4 ] \
      && [ "$(count_line "$s2" '      - name: Toolchain from rust-toolchain.toml')" -eq 1 ] \
      && [ "$(count_line "$s2" '        run: |')" -eq 1 ] \
      && [ "$(count_line "$s2" '          rustup show active-toolchain')" -eq 1 ] \
      && [ "$(count_line "$s2" '          rustup component add clippy rustfmt')" -eq 1 ]; } || f="$f test 第 2 步（toolchain）不是整行 4 行（name / run: | / 两条 rustup）;"
    { [ "$(step_keys "$s3")" = "name run " ] && [ "$(code_line_count "$s3")" -eq 2 ] \
      && [ "$(count_line "$s3" '      - name: cargo build ${{ matrix.packages_flag }} ${{ matrix.extra_flags }}')" -eq 1 ] \
      && [ "$(count_line "$s3" '        run: cargo build ${{ matrix.packages_flag }} ${{ matrix.extra_flags }}')" -eq 1 ]; } || f="$f test 第 3 步（build）不是整行 name + run: cargo build matrix.packages_flag + matrix.extra_flags（或被塞了 if / continue-on-error / 额外开关）;"
    { [ "$(step_keys "$s4")" = "name run " ] && [ "$(code_line_count "$s4")" -eq 2 ] \
      && [ "$(count_line "$s4" '      - name: cargo test ${{ matrix.packages_flag }} ${{ matrix.extra_flags }}')" -eq 1 ] \
      && [ "$(count_line "$s4" '        run: cargo test ${{ matrix.packages_flag }} ${{ matrix.extra_flags }}')" -eq 1 ]; } || f="$f test 第 4 步（test）不是整行 name + run: cargo test matrix.packages_flag + matrix.extra_flags（或被塞了 if / continue-on-error / --no-run / --exclude / --skip）;"
    total_run="$(printf '%s\n' "$tj" | grep -cE '^        run:' || true)"
    [ "$total_run" -eq 3 ] || f="$f test job 块里 ^        run: 行总数不是 3（toolchain 的 run: | + cargo build + cargo test；实际 $total_run）—— 多出来的一行就是多塞的命令;"
    if [ -z "$f" ]; then
      ok "ci.yml 的 test job 整行精确命中：4 步（checkout / toolchain / cargo build / cargo test）、job+strategy+step 键全在白名单（无 if / continue-on-error / env / shell）、两条 run 行各恰 1 次、run: 总数 3"
    else
      ng "ci.yml 的 test job 不达标：$f"
    fi
  fi

  # ── 12. ci.yml 的 lint job（job 级键白名单 + 守卫那一步）──
  lb="$(job_block lint)"
  if [ -z "$lb" ]; then
    ng "ci.yml 里没有 job 块 lint（覆盖守卫没地方跑）"
  else
    f=""
    [ "$(job_keys "$lb")" = "name runs-on steps " ] || f="$f lint 的 job 级键不是 name/runs-on/steps（实际：$(job_keys "$lb")；job 级挂 if / continue-on-error 会让守卫红但 job 判绿 = 绕过，不允许）;"
    n_two=0
    for ((i = 1; i <= $(job_step_count "$lb"); i++)); do
      st="$(job_step "$lb" "$i")"
      if [ "$(count_line "$st" '        run: bash scripts/check-test-shards.sh check')" -ge 1 ]; then
        n_two=$((n_two + 1))
        kk="$(step_keys "$st")"
        [ "$kk" = "name run " ] || f="$f lint 里守卫那一步的键是「$kk」（应为 name/run；挂 if / continue-on-error 会绕过守卫）;"
        [ "$(code_line_count "$st")" -eq 2 ] || f="$f lint 里守卫那一步的代码行数不是 2（实际 $(code_line_count "$st")）;"
        [ "$(count_line "$st" '      - name: bash scripts/check-test-shards.sh check')" -eq 1 ] || f="$f lint 里守卫那一步的 name 不是整行「      - name: bash scripts/check-test-shards.sh check」;"
      fi
    done
    [ "$n_two" -eq 1 ] || f="$f lint job 里整行「        run: bash scripts/check-test-shards.sh check」的步不是 1 个（实际 $n_two）;"
    if [ -z "$f" ]; then
      ok "ci.yml 的 lint job：job 级键只有 name/runs-on/steps（job 级 if / continue-on-error 会红），守卫那一步整行 run 恰 1 次、步键只有 name/run、代码行数 2（步上挂 if: false / continue-on-error 也会红）"
    else
      ng "ci.yml 的 lint job 守卫步不达标：$f"
    fi
  fi

  # ── 13. ci.yml 的 wasm job 对 cordis-wasm 的覆盖（提交 fixture 那遍始终跑）──
  wb="$(job_block wasm)"
  if [ -z "$wb" ]; then
    ng "ci.yml 里没有 job 块 wasm（cordis-wasm 的排除项没地方覆盖）"
  else
    f=""
    [ "$(job_keys "$wb")" = "name runs-on steps " ] || f="$f wasm 的 job 级键不是 name/runs-on/steps（实际：$(job_keys "$wb")）;"
    [ "$(count_line "$wb" '        run: cargo test -p cordis-wasm')" -eq 2 ] || f="$f wasm job 里整行「        run: cargo test -p cordis-wasm」不是恰 2 条（提交 fixture 那遍 + 刚构建产物那遍；实际 $(count_line "$wb" '        run: cargo test -p cordis-wasm')）;"
    [ "$(count_line "$wb" '          CORDIS_WASM_FIXTURE_DIR: ${{ runner.temp }}/wasm-fixtures')" -eq 1 ] || f="$f wasm job 里 CORDIS_WASM_FIXTURE_DIR 的整行不是恰 1 处;"
    n_two=0
    n_env=0
    n_plain_uncond=0
    for ((i = 1; i <= $(job_step_count "$wb"); i++)); do
      st="$(job_step "$wb" "$i")"
      [ "$(count_line "$st" '        run: cargo test -p cordis-wasm')" -ge 1 ] || continue
      n_two=$((n_two + 1))
      has_env=0
      [ "$(count_line "$st" '          CORDIS_WASM_FIXTURE_DIR: ${{ runner.temp }}/wasm-fixtures')" -ge 1 ] && has_env=1
      kk="$(step_keys "$st")"
      case "$kk" in
        "name run " | "env if name run " | "if name run ") ;;
        *) f="$f wasm 的 cordis-wasm 步键是「$kk」（只允许 name / if / env / run；不许 continue-on-error 等）;" ;;
      esac
      if [ "$has_env" = 1 ]; then
        n_env=$((n_env + 1))
        [ "$(count_line "$st" "        if: steps.target.outputs.available == 'true'")" -eq 1 ] || f="$f 带 CORDIS_WASM_FIXTURE_DIR 的 cordis-wasm 步没有整行「        if: steps.target.outputs.available == 'true'」;"
      elif ! step_has_key "$st" if; then
        n_plain_uncond=$((n_plain_uncond + 1))
        { [ "$kk" = "name run " ] && [ "$(code_line_count "$st")" -eq 2 ]; } || f="$f 仓库提交-fixture 那步（不设 CORDIS_WASM_FIXTURE_DIR、不挂 if）不是 name/run 两行（实际键「$kk」、代码行数 $(code_line_count "$st")）;"
        [ "$(count_line "$st" '      - name: cargo test -p cordis-wasm（仓库提交的 fixture：原 cargo test --workspace 那遍，始终跑）')" -eq 1 ] || f="$f 仓库提交-fixture 那步的 name 不是整行「cargo test -p cordis-wasm（仓库提交的 fixture：原 cargo test --workspace 那遍，始终跑）」;"
      fi
    done
    [ "$n_two" -eq 2 ] || f="$f wasm job 里跑 cargo test -p cordis-wasm 的步不是 2 个（实际 $n_two）;"
    [ "$n_env" -eq 1 ] || f="$f wasm job 里带 CORDIS_WASM_FIXTURE_DIR 的 cordis-wasm 步不是 1 个（实际 $n_env）;"
    [ "$n_plain_uncond" -eq 1 ] || f="$f wasm job 里不设 CORDIS_WASM_FIXTURE_DIR、不挂 if 的 cordis-wasm 步不是 1 个（实际 $n_plain_uncond）—— 提交 fixture 那遍必须无条件跑;"
    if [ -z "$f" ]; then
      ok "ci.yml 的 wasm job 覆盖 cordis-wasm：2 条整行 cargo test -p cordis-wasm —— 一条不设 CORDIS_WASM_FIXTURE_DIR 且不挂 if（提交的 fixture，始终跑，校验面不收窄），一条设 CORDIS_WASM_FIXTURE_DIR + available == true（刚构建产物）；步键只允许 name/if/env/run"
    else
      ng "ci.yml 的 wasm job 对 cordis-wasm 的覆盖不达标：$f"
    fi
  fi

  echo
  echo "# 结果：PASS $pass / FAIL $fail"
  if [ "$fail" -ne 0 ]; then
    echo "check-test-shards 失败：$fail 项"
    exit 1
  fi
}

case "${1:-}" in
  check) cmd_check ;;
  matrix) cmd_matrix ;;
  -h | --help) usage ;;
  "")
    usage >&2
    exit 2
    ;;
  *)
    echo "未知子命令：$1" >&2
    usage >&2
    exit 2
    ;;
esac
