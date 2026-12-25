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
# doctest 一起跑，与原来的 `cargo test --workspace` 口径一致；`#[ignore]` 不增不减。
#
# 用法：
#   bash scripts/check-test-shards.sh check    # 覆盖守卫（只依赖 bash + awk + grep + sort）
#   bash scripts/check-test-shards.sh matrix   # 打印 GitHub Actions 的 strategy.matrix（compact JSON）
#
# 守卫判据（任一条不满足即红 exit 1，逐条 PASS / FAIL 行见输出）：
#   1. 批次表齐整：BATCH_ORDER 与三张表（PACKAGES / LABELS / FLAGS）逐一对上，批次不重名、每批至少一个包；
#   2. 批次里的包名都是 workspace 成员（拼错 / 改名后残留 → 红）；
#   3. 同一个包不出现在两个批次里（重复跑 → 红）；
#   4. 批次并集 ∪「已由别的 job 覆盖」的排除项（EXCLUDED_*）= workspace 成员全集：
#      **缺哪个成员就点名哪个并红**（新 crate 进 workspace 忘了加批次 → CI 红，不静默漏测）；
#   5. 排除项合法：必须有 covered_by 与 reason（理由非空）；被排除的包是 workspace 成员、且没有同时
#      出现在批次里；covered_by 是 ci.yml 里确实存在的 job（`^  <job>:`）；ci.yml 里确实有
#      `cargo test -p <包>` 这条命令（排除项真的由那个 job 跑，不是把覆盖丢掉）；
#   6. flags 白名单：extra_flags 只允许空串或 `--features wasm`，且 `--features wasm` 只允许在
#      `runtime` 批（原 `cargo test --workspace` 因为 rscordis 依赖 cordis-runtime 的 wasm feature，
#      workspace 级 feature 统一让 `tests/wasm_smoke.rs` 也编也跑；批次独立构建后没有这层统一，
#      所以 runtime 批必须显式带上它，否则那 2 条用例会被静默漏掉 —— 这一条就是防它）；
#   7. ci.yml 接线没被改坏：必须有 `bash scripts/check-test-shards.sh check`（守卫在 lint job 里跑）与
#      `bash scripts/check-test-shards.sh matrix`（矩阵来自本脚本，不是写死在 workflow 里），
#      test job 的 build / test 命令必须原样是
#      `cargo build ${{ matrix.packages_flag }} ${{ matrix.extra_flags }}` /
#      `cargo test ${{ matrix.packages_flag }} ${{ matrix.extra_flags }}`
#      （防止有人在 workflow 里塞 `--no-run` / `--lib` / `--exclude` 之类跳测试的开关），
#      且矩阵来自 `fromJSON(needs.test-shards.outputs.matrix)`。
#
# 与 `cargo metadata` 的关系：workspace 成员集合直接从根 `Cargo.toml` 的 `[workspace].members` 读
# （不需要 cargo —— agent 容器里没有 cargo 也能跑）。PATH 里有 cargo 时（CI 的 lint job、项目容器
# `dsh-cordis-rs-dev`）额外跑一次 `cargo metadata --no-deps` 交叉核对「`workspace_members` 的路径
# 集合 == 宿主 Cargo.toml 解析出的成员路径集合」，两边不一致就红（防止 members 写了 glob / 解析看漏）。
# 项目容器里跑法（容器没有 python3 也不需要它）：
#   docker exec -w /work/.worktrees/cordis-rs-<任务号> dsh-cordis-rs-dev bash scripts/check-test-shards.sh check
set -uo pipefail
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
# 键 = 被排除的包；值是覆盖它的 job（必须在 ci.yml 里存在）与理由（必须非空）。
declare -A EXCLUDED_COVERED_BY=(
  [cordis-wasm]="wasm"
)
declare -A EXCLUDED_REASON=(
  [cordis-wasm]="cordis-wasm 的用例由 wasm job 的 cargo test -p cordis-wasm 跑（CORDIS_WASM_FIXTURE_DIR 指到刚构建的 guest 产物，比仓库提交的 fixture 更新）；wasm target 装不上时 wasm job 有降级步用仓库提交的 fixture 跑同一条命令，所以用例在任何情况下都有人跑。原来 cargo test --workspace 也会再跑一遍它，test 矩阵不再重复跑"
)
EXCLUDED_ORDER=(cordis-wasm)

pass=0
fail=0
ok() { echo "PASS $*"; pass=$((pass + 1)); }
ng() { echo "FAIL $*"; fail=$((fail + 1)); }

usage() {
  echo "用法：bash scripts/check-test-shards.sh check|matrix"
  echo "  check   测试分批覆盖守卫（批次表 ↔ workspace 成员 ↔ ci.yml 接线；红则 exit 1）"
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

# 根 Cargo.toml 的 [workspace].members → 成员路径（支持 glob 展开，路径相对于仓库根）。
read_member_paths() {
  local p d
  local -a raw
  raw=($(awk '
    /^members[[:space:]]*=[[:space:]]*\[/ {
      inb = 1; line = $0; sub(/^members[[:space:]]*=[[:space:]]*\[/, "", line)
      if (index(line, "]") > 0) { sub(/\].*/, "", line); print line; inb = 0 } else { print line }
      next
    }
    inb { line = $0; if (index(line, "]") > 0) { sub(/\].*/, "", line); print line; inb = 0 } else { print line } }
  ' Cargo.toml | grep -oE '"[^"]+"' | tr -d '"'))
  for p in "${raw[@]}"; do
    for d in $p; do
      [ -n "$d" ] && printf '%s\n' "$d"
    done
  done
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
  local -a member_paths member_names batch_pkgs

  echo "# 测试分批覆盖守卫：scripts/check-test-shards.sh check（批次表 ↔ Cargo.toml workspace members ↔ ci.yml 接线）"
  echo "# 批次表（唯一来源：本脚本顶部）："
  for b in "${BATCH_ORDER[@]}"; do
    printf '#   %-9s : %s\n' "$b" "${BATCH_PACKAGES[$b]:-（缺）}"
  done
  for p in "${EXCLUDED_ORDER[@]}"; do
    printf '#   [由别的 job 覆盖] %-12s → %s job（%s）\n' "$p" "${EXCLUDED_COVERED_BY[$p]:-?}" "${EXCLUDED_REASON[$p]:-（缺理由）}"
  done
  echo

  # ── 0. workspace 成员（Cargo.toml）──
  mapfile -t member_paths < <(read_member_paths)
  member_names=()
  if [ "${#member_paths[@]}" -eq 0 ]; then
    ng "根 Cargo.toml 里解析不到 [workspace].members（空集不静默跳过）"
  else
    for d in "${member_paths[@]}"; do
      if [ ! -f "$d/Cargo.toml" ]; then
        ng "workspace 成员目录 $d 里没有 Cargo.toml"
        continue
      fi
      n="$(member_crate_name "$d")"
      if [ -z "$n" ]; then
        ng "workspace 成员 $d 的 Cargo.toml 里读不到 [package].name"
        continue
      fi
      member_names+=("$n")
    done
  fi
  is_member() {
    local x="$1" mm
    for mm in "${member_names[@]}"; do [ "$mm" = "$x" ] && return 0; done
    return 1
  }

  # ── 1. 批次表齐整 ──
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

  # ── 2. 批次里的包都是 workspace 成员 + 3. 不重包 ──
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
    ok "没有包出现在两个批次里（同一测试只跑一遍）"
  else
    ng "有包出现在两个批次里（会重复跑）：$dup"
  fi

  # ── 4. extra_flags 白名单 ──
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
    ok "extra_flags 白名单：只有 runtime 批带 --features wasm（补回 workspace 级 feature 统一：tests/wasm_smoke.rs 要它才编）"
  else
    ng "extra_flags 不合法：$f"
  fi

  # ── 5. 排除项合法 ──
  f=""
  for p in "${EXCLUDED_ORDER[@]}"; do
    is_member "$p" || f="$f 被排除的 $p 不是 workspace 成员;"
    for s in "${batch_pkgs[@]}"; do
      [ "$s" = "$p" ] && f="$f 被排除的 $p 同时出现在批次里（要么排除、要么跑，不许两头占）;"
    done
    by="${EXCLUDED_COVERED_BY[$p]:-}"
    why="${EXCLUDED_REASON[$p]:-}"
    [ -n "$by" ] || f="$f 排除项 $p 没写 covered_by;"
    [ -n "$why" ] || f="$f 排除项 $p 没写 reason（理由非空才算数）;"
    if [ -n "$by" ]; then
      grep -qE "^  ${by}:" "$ci" || f="$f 排除项 $p 的 covered_by=[${by}] 在 ci.yml 里没有这个 job;"
    fi
    grep -qF "cargo test -p $p" "$ci" || f="$f ci.yml 里找不到「cargo test -p $p」（排除项指向的覆盖命令不在）;"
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
    ok "排除项合法：${EXCLUDED_ORDER[*]} 记了 covered_by + reason，covered_by 的 job 在 ci.yml 里存在，且 ci.yml 里真有对应的 cargo test -p <包>"
  else
    ng "排除项不合法：$f"
  fi

  # ── 6. 覆盖完整：批次并集 ∪ 排除项 == workspace 成员 ──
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

  # ── 7. cargo metadata 交叉核对（PATH 里有 cargo 时）──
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

  # ── 8. ci.yml 接线 ──
  if [ ! -f "$ci" ]; then
    ng "找不到 $ci"
  else
    if grep -qF 'bash scripts/check-test-shards.sh check' "$ci"; then
      ok "ci.yml 里接了覆盖守卫：bash scripts/check-test-shards.sh check"
    else
      ng "ci.yml 里找不到 bash scripts/check-test-shards.sh check（守卫没接进 CI）"
    fi
    if grep -qF 'bash scripts/check-test-shards.sh matrix' "$ci" && grep -qF 'matrix: ${{ fromJSON(needs.test-shards.outputs.matrix) }}' "$ci"; then
      ok "ci.yml 的 test 矩阵由本脚本生成：bash scripts/check-test-shards.sh matrix → fromJSON(needs.test-shards.outputs.matrix)"
    else
      ng "ci.yml 的 test 矩阵不是由 bash scripts/check-test-shards.sh matrix 生成（fromJSON(needs.test-shards.outputs.matrix) 对不上）—— 写死的批次会与批次表漂移"
    fi
    if grep -qF 'cargo build ${{ matrix.packages_flag }} ${{ matrix.extra_flags }}' "$ci" && grep -qF 'cargo test ${{ matrix.packages_flag }} ${{ matrix.extra_flags }}' "$ci"; then
      ok "ci.yml 的 test 批命令原样是 cargo build / cargo test 的 matrix.packages_flag + matrix.extra_flags（没有跳测试的开关）"
    else
      ng "ci.yml 的 test 批命令不是原样的 cargo build / cargo test + matrix.packages_flag / matrix.extra_flags（可能在 workflow 里塞了 --no-run / --lib / --exclude 之类跳测试的开关）"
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
