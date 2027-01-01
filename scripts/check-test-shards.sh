#!/usr/bin/env bash
# 测试覆盖守卫 + CI 矩阵产物生成：bash scripts/check-test-shards.sh
#
# 取数比对一律用 here-string（`grep -qx … <<< "$var"`），不用 `printf … | grep -q`：脚本头是
# set -uo pipefail，grep 命中提前退出会把 printf 打成 SIGPIPE、把「名字存在」误判成不存在
# （P1-02 / T8 顺手收的同型管道，语义 / 输出不变）。
# 测试覆盖守卫 + CI 矩阵产物生成：bash scripts/check-test-shards.sh [check|emit-matrix test|emit-matrix fresh|emit-clippy fast|emit-clippy wasm]
#
# 背景：CI 的 test 把 workspace 全部测试目标（lib / bin / 每个 tests/*.rs / doctest）按测试二进制粒度拆进
# 两个并行矩阵 job：`test`（提交 fixture 一遍）与 `test-fresh`（cordis-wasm 用刚构建的 guest fixture 再跑
# 一遍，CTO 口径 M2 选 A）。批次表的唯一来源是本脚本顶部的 TABLE_TEST / TABLE_FRESH 表（git 里只有这一份；
# ci.yml 的 strategy.matrix.include 逐行等于 emit-matrix 的输出，check 会逐字核）。
#
# 选择子语法（TABLE 里空格分隔的 token）：
#   lib:<pkg>[#wasm]            -> cargo test -p <pkg>[ --features wasm] --lib
#   bin:<pkg>/<name>            -> cargo test -p <pkg> --bin <name>
#   test:<pkg>/<name>[#wasm]    -> cargo test -p <pkg>[ --features wasm] --test <name>
#   doc:<pkg>                   -> cargo test -p <pkg> --doc
#   example:<pkg>/<name>[#wasm] -> cargo build -p <pkg>[ --features wasm] --example <name>
# 同组、同包、同 wasm 标记的选择子合成一条 cargo 命令；#wasm 只允许出现在 cordis-runtime 上。
#
# 批次命令的 run 外壳（判据 15）：每批 matrix cmd 不是 `&&` 短路链，而是「全部执行 + 汇总失败」——
# 所有命令包在 `t <序号> cargo ...` 里，t() 在单条失败时累计计数并打印失败命令（不中断后续），
# 整批跑完后计数非 0 就 exit 1（step 红）；覆盖不变（命令一条不少）。
#
# 用法：
#   bash scripts/check-test-shards.sh check                       # 守卫（红则 exit 1）
#   bash scripts/check-test-shards.sh emit-matrix test|fresh      # 输出 ci.yml 的 matrix include 行（10 空格缩进）
#   bash scripts/check-test-shards.sh emit-clippy fast|wasm       # 输出两个 clippy job 的 -p 列表
#
# 依赖口径：bash 4+（declare -A / mapfile）与 coreutils（awk / grep / sort / sed / tr / diff）；不需要 python3、
# 不需要联网。macOS 自带 bash 3.2 会在脚本开头被版本检查拦下（明确红）。PATH 里有 cargo 时再跑一次
# cargo metadata --no-deps 交叉核对 workspace 成员。项目容器里跑法（容器没有 python3）：
#   docker exec -w /work/.worktrees/cordis-rs-<任务号> dsh-cordis-rs-dev bash scripts/check-test-shards.sh check
#
# 维护须知（有意的 fail-loud，不是误红）：本脚本逐字锁死 ci.yml 的 job 集合、job / strategy / step 键白名单、
# 每条 run: 命令、matrix include 行、cmd 外壳与 cache key（判据 8-15）。常规维护要改 ci.yml 的步结构 / action 版本 /
# 命令时，必须同步改本脚本的 TABLE_* 或期望行 —— 报错会点名哪条不达标；只改 ci.yml 不同步脚本会直接红。
#
# 守卫判据（任一条不满足即红 exit 1）：
#   1. workspace 成员：根 Cargo.toml 的 [workspace].members 必须写全（glob 直接红、成员不重复），目录里有
#      Cargo.toml 且读得到 [package].name；
#   2. 目标清单（从文件系统 + 成员 Cargo.toml 派生，不依赖 cargo）：每个成员的 lib、doc、每个 tests/*.rs
#      的 test 目标、bin（Cargo.toml 的 [[bin]] 或 src/main.rs）、example（Cargo.toml 的 [[example]] 或 examples/*.rs）；PATH 里有 cargo 时再核 workspace_members；
#   3. 选择子语法合法、引用的目标都在清单里（拼错 / 改名 / 删文件后残留 -> 红）；
#   4. TABLE_TEST 里每个目标恰好出现一次（重包 / 漏目标都点名红 —— 新 tests/*.rs 忘了进表 -> CI 红）；
#      #wasm 只允许 cordis-runtime；
#   5. 构建面：每个成员的 lib 与每个 bin 都被 TABLE_TEST 的选择子覆盖（cargo test 会编译 lib + bin）；
#      example 由 TABLE_TEST（hello）与 wasm-host job（wasm_host，见判据 12）覆盖；
#   6. TABLE_FRESH 的选择子集合必须恰好等于 TABLE_TEST 里 cordis-wasm 的目标集合（第二遍只重跑它）；
#   7. ci.yml 的 env 有两行 CARGO_INCREMENTAL / CARGO_PROFILE_DEV_DEBUG 且都为 "0"；
#   8. matrix 产物：test / test-fresh 两个 job 的 include 行逐行等于 emit-matrix 的输出（矩阵被改 /
#      被塞参数 -> 红）；test 的 run 行整行是 run: matrix.cmd，test-fresh 的 matrix test 步是 run 块（开头是
#      §9.2 target 降级分支，命令行是整行 matrix.cmd）；test-fresh 的矩阵 test 步带 env CORDIS_WASM_FIXTURE_DIR
#      （step 级：job 级 env 不能用 runner 上下文）；emitted cmd 的 flag 计数回读必须与 TABLE 选择子计数一致
#      （--lib / --doc / --test / --bin / --example / --features wasm）；
#   9. 禁用项：全文不许有 YAML 的 if: / continue-on-error: 键；非注释行不许出现 --no-run / --skip /
#      --exclude / --release / --ignored 开关；每个 job 的 job 级键与每个 step 的键都在白名单里；
#  10. job 集合恰为 gates / clippy-fast / clippy-wasm / guest-sdk / wasm-host / test / test-fresh；
#      每道 lint 门（fmt / doc / lint-wiki / check-deps / check-test-shards / check-parity-items /
#      check-p1-parity-items / check-p1-02-fixtures / check-parity-refs / check-wasm-parity-items / check-ac09）各恰一条整行 run；
#      两个 clippy job 的 -p 列表合起来恰好覆盖全部 workspace 成员一次（emit-clippy 与 ci.yml 逐字核）；
#  11. guest-sdk job：cd guest + cargo test -p cordis-plugin-sdk 各恰 1 行；
#  12. wasm-host job：guest 构建（cache 命中复用 / 未命中才真编）+ cargo build --example wasm_host +
#      cargo run -q --example wasm_host + grep -q 'helloworld' 各恰 1 行；
#  13. 缓存接线：cargo registry cache（key 按 Cargo.lock）恰 6 处（gates / clippy-fast / clippy-wasm / wasm-host /
#      test / test-fresh）+ gates 的 cargo fetch --locked；guest fixture 产物 cache（key 含 guest/** 与构建脚本摘要）恰 2 处（wasm-host /
#      test-fresh），且命中时跳过重编的 shell 分支在（YAML 里没有 if:）。
#  14. §9.2 / A-5 的 target 降级分支（不静默删）：`rustup target add wasm32-wasip2` 装不上时，`wasm-host` 与
#      `test-fresh` 用 shell 标志位（`id: wasm-target` 写 available=true/false）打 `::warning` 并**显式记录**跳过
#      （guest 构建 / wasm_host 示例 / cordis-wasm 新 fixture 那遍）；提交 fixture 那遍在 test 矩阵里恒跑。
#      整行锁死（含正向路径）：target add 步（含降级文案）、available=true 恰 2 行、available=false 恰 2 行、
#      4 处 `steps.wasm-target.outputs.available` 分支、跳过分支的 `exit 0` 恰 4 行、2 处 guest 构建跳过记录、
#      wasm_host 与 test-fresh 各自的跳过 warning（各恰 1 行），并且 test-fresh 的 `matrix.cmd` 与 wasm-host 的
#      `cargo build … --example wasm_host` 上一行必须是 `fi`（跳过分支之后紧跟真命令，提前 exit 0 / 改坏
#      available=true 都红）；仍不许用 YAML 的 if:（全局判据 9）。
#  15. matrix cmd 的「全部执行 + 汇总失败」外壳（PR #111 收尾）：test / test-fresh 每批 cmd 必须以
#      CMD_PROLOGUE 开头、以 CMD_EPILOGUE 结尾，全文不含 `&&`；正文每个命令是 `t <序号> cargo test|build ...; `，
#      序号从 1 连续递增，命令数等于按 TABLE 选择子独立推算的应有命令数（每 (pkg#wasm) 键：lib/bin/test
#      任一 → 1 条、doc → 1 条、每个 example → 1 条）；少命令 / 改回 `&&` 短路链会红，改 `ci.yml`
#      去掉累计失败（破坏 CMD_PROLOGUE / CMD_EPILOGUE 形状）也会红；另有**执行级自证**（bash -e 下
#      `t 1 false; t 2 echo AFTER;` 必须输出 AFTER 且整段 exit 非 0）——只改形状不改语义的 prologue /
#      epilogue 会被它拦住。
set -uo pipefail

# bash 版本检查（declare -A / mapfile 要 bash 4+）：先给明确红，不等到 declare 那行才炸。
if [ "${BASH_VERSINFO[0]:-0}" -lt 4 ]; then
  echo "FAIL 本脚本需要 bash 4+（用了 declare -A / mapfile），当前 bash 是 ${BASH_VERSION:-未知}；macOS 自带的 bash 3.2 请改用 bash 5 或走 CI"
  exit 1
fi

cd "$(dirname "$0")/.." || exit 1
ci='.github/workflows/ci.yml'

# ── 批次表（唯一来源）──────────────────────────────────────────────────────────────
# 每行：group_name|label|selector selector ...
# TABLE_TEST：提交 fixture 一遍，覆盖 workspace 全部测试目标恰好一次
TABLE_TEST=(
  "core+loader+plugins+dsh+store|core+loader+plugins+dsh+store（12 个无 wasmtime 成员的所有测试目标）| lib:cordis-core doc:cordis-core test:cordis-core/api_signatures test:cordis-core/config_diff test:cordis-core/context_seam test:cordis-core/derive_config test:cordis-core/effect_lifecycle test:cordis-core/events test:cordis-core/failure_isolation test:cordis-core/fiber_state test:cordis-core/inject_intercept test:cordis-core/internal_events test:cordis-core/liveness test:cordis-core/logger_exporter test:cordis-core/ownership test:cordis-core/plugin_events test:cordis-core/provide_named test:cordis-core/reentrant test:cordis-core/schema test:cordis-core/scope test:cordis-core/service_names test:cordis-core/services test:cordis-core/volatile_config test:cordis-core/waits test:cordis-core/wasm_error_codes lib:cordis-core-macros doc:cordis-core-macros lib:cordis-loader doc:cordis-loader test:cordis-loader/compose test:cordis-loader/emit test:cordis-loader/entry test:cordis-loader/errors test:cordis-loader/fs test:cordis-loader/group test:cordis-loader/include test:cordis-loader/include_journal test:cordis-loader/include_persist test:cordis-loader/isolation test:cordis-loader/loader test:cordis-loader/loader_events test:cordis-loader/locate test:cordis-loader/patch test:cordis-loader/read_bytes test:cordis-loader/reload test:cordis-loader/resolve test:cordis-loader/scope_keys test:cordis-loader/self_dispose test:cordis-loader/tree test:cordis-loader/value test:cordis-loader/volatile_update test:cordis-loader/yaml lib:cordis-plugin-logger-console doc:cordis-plugin-logger-console test:cordis-plugin-logger-console/console lib:cordis-plugin-timer doc:cordis-plugin-timer test:cordis-plugin-timer/realtime test:cordis-plugin-timer/timer lib:cordis-plugin-group doc:cordis-plugin-group test:cordis-plugin-group/names lib:cordis-plugin-include doc:cordis-plugin-include test:cordis-plugin-include/names lib:cordis-plugin-hmr doc:cordis-plugin-hmr test:cordis-plugin-hmr/h1 test:cordis-plugin-hmr/h2 test:cordis-plugin-hmr/h3 lib:dsh-core doc:dsh-core test:dsh-core/ac1_runtime test:dsh-core/ac2_invariant test:dsh-core/ac4_runtime test:dsh-core/ac5_lifecycle test:dsh-core/derive test:dsh-core/developer_header test:dsh-core/envelope test:dsh-core/error_readability test:dsh-core/fold test:dsh-core/header_cut test:dsh-core/message_shape test:dsh-core/p101_b16_b22 test:dsh-core/p101_b23_b29 test:dsh-core/p1_02_ac10_fork_parent_source test:dsh-core/p1_02_ac1_reopen test:dsh-core/p1_02_ac2_ts_write_rust_read_append test:dsh-core/p1_02_ac3_rust_write_ts_read test:dsh-core/p1_02_ac4_checkpoint_before_model_request test:dsh-core/p1_02_ac4_projection_matches_log_replay test:dsh-core/p1_02_ac5_golden_samples test:dsh-core/p1_02_ac6_torn_frame_repair test:dsh-core/p1_02_ac6_zstd_roundtrip test:dsh-core/p1_02_ac8_reserve_deletion test:dsh-core/p1_02_ac8_write_lease_exclusion test:dsh-core/p1_02_ac9_cancel_semantics test:dsh-core/p1_02_cancel test:dsh-core/p1_02_codes test:dsh-core/p1_02_session_data_persistence test:dsh-core/p1_02_u5_state_handles test:dsh-core/p1_03_ac1_vocabulary test:dsh-core/p1_03_ac2_sse_events test:dsh-core/p1_03_ac3_error_retry test:dsh-core/p1_03_ac4_token_meter test:dsh-core/p1_03_ac5_replay_offline test:dsh-core/p103_assembly_stream test:dsh-core/p103_request_wire test:dsh-core/p103_provider_api_key test:dsh-core/p102_b13_write_lease test:dsh-core/p102_b14_deletion_reservation test:dsh-core/p102_b15_write_path test:dsh-core/p102_b16_live_routing test:dsh-core/p102_b17_interrupted_closers test:dsh-core/p102_b18_cancel_semantics test:dsh-core/p102_b19_fork_parent_source test:dsh-core/p102_b1_row_shape test:dsh-core/p102_b20_pending_stat_list test:dsh-core/p102_b21_persisted_data_lifecycle test:dsh-core/p102_b22_v4_relationship_ledger test:dsh-core/p102_b23_projection_registry test:dsh-core/p102_b24_checkpoint_boundaries test:dsh-core/p102_b25_handle_refusals test:dsh-core/p102_b2_seq_ranges test:dsh-core/p102_b3_path_layout test:dsh-core/p102_b4_torn_tail test:dsh-core/p102_b5_mid_log_corruption test:dsh-core/p102_b6_inherited_cut test:dsh-core/p102_b7_format_and_generation_selection test:dsh-core/p102_b8_zstd_frame_scan test:dsh-core/p102_b9_zstd_roundtrip test:dsh-core/p103_transport_http test:dsh-core/request_header test:dsh-core/scope test:dsh-core/surface_metadata test:dsh-core/surface_replace test:dsh-core/tool_result test:dsh-core/unknown_types test:dsh-core/vocabulary test:dsh-core/wire_roundtrip test:dsh-core/p105_definition test:dsh-core/p105_registry test:dsh-core/p1_05_ac4_visibility test:dsh-core/p105_ptc_interface test:dsh-core/p105_pipeline test:dsh-core/p1_05_ac1_waterfall test:dsh-core/p1_05_ac2_failure_result test:dsh-core/p105_timeout_batch test:dsh-core/p1_05_ac3_cancel_timeout test:dsh-core/p104_context_vars test:dsh-core/p104_sections test:dsh-core/p104_assemble test:dsh-core/p104_config test:dsh-core/p104_projection test:dsh-core/p1_04_ac1_order_prefix test:dsh-core/p1_04_ac3_variables test:dsh-core/p1_04_ac4_golden test:dsh-core/p104_tools_order test:dsh-core/p1_04_ac2_tool_schema test:dsh-core/p104_bridge_scope test:dsh-core/p104_admission test:dsh-core/p106_registry test:dsh-core/p106_inbox test:dsh-core/p106_step test:dsh-core/p106_turn test:dsh-core/p106_flow test:dsh-core/p1_06_ac test:dsh-core/p107_fs_local test:dsh-core/p107_fs_patch test:dsh-core/p107_fs_sandbox test:dsh-core/p107_fs_seam test:dsh-core/p107_sandbox test:dsh-core/p107_sandbox_local test:dsh-core/p107_sandbox_policy test:dsh-core/p1_07_ac lib:cordis-plugin-store doc:cordis-plugin-store test:cordis-plugin-store/check test:cordis-plugin-store/entries test:cordis-plugin-store/home test:cordis-plugin-store/index test:cordis-plugin-store/lock test:cordis-plugin-store/package test:cordis-plugin-store/vendor lib:dsh-provider-echo doc:dsh-provider-echo test:dsh-provider-echo/extension_point lib:dsh-transport-ureq doc:dsh-transport-ureq test:dsh-transport-ureq/loopback test:dsh-transport-ureq/p1_03_live_deepseek"
  "runtime|runtime（cordis-runtime：lib / 10 测试文件 / doctest / hello 示例 + wasm_smoke）|lib:cordis-runtime doc:cordis-runtime test:cordis-runtime/api_signatures test:cordis-runtime/e2e test:cordis-runtime/exec test:cordis-runtime/file_store test:cordis-runtime/hello test:cordis-runtime/log_level_exporter test:cordis-runtime/logging test:cordis-runtime/m3_smoke test:cordis-runtime/timer_driver test:cordis-runtime/watch_driver example:cordis-runtime/hello test:cordis-runtime/wasm_smoke#wasm"
  "m5-a|M5-a：rscordis（upgrade + host* / cli / error_codes / resolve / tool_env + lib / bin / doc）|lib:rscordis bin:rscordis/rscordis doc:rscordis test:rscordis/upgrade test:rscordis/host test:rscordis/host_contract test:rscordis/host_signals test:rscordis/cli test:rscordis/error_codes test:rscordis/resolve test:rscordis/tool_env"
  "m5-b|M5-b：rscordis（local_install）|test:rscordis/local_install"
  "m5-c|M5-c：rscordis（doctor + registry_install + verify）|test:rscordis/doctor test:rscordis/registry_install test:rscordis/verify"
  "m5-d|M5-d：rscordis（pack_publish + offline + index_search + tool）|test:rscordis/pack_publish test:rscordis/offline test:rscordis/index_search test:rscordis/tool test:rscordis/e2e_ghcr"
  "wasm-c-a|cordis-wasm 提交 fixture A：failures + host + resolver|lib:cordis-wasm test:cordis-wasm/failures test:cordis-wasm/host test:cordis-wasm/resolver"
  "wasm-c-b|cordis-wasm 提交 fixture B：events + parity + timers + doctest|test:cordis-wasm/events test:cordis-wasm/parity test:cordis-wasm/timers doc:cordis-wasm"
  "wasm-c-c|cordis-wasm 提交 fixture C：dynamic + services|test:cordis-wasm/dynamic test:cordis-wasm/services"
  "wasm-c-d|cordis-wasm 提交 fixture D：adapter + reload|test:cordis-wasm/adapter test:cordis-wasm/reload"
)
# TABLE_FRESH：cordis-wasm 的第二遍（CORDIS_WASM_FIXTURE_DIR 指刚构建的 guest fixture）
TABLE_FRESH=(
  "wasm-f-a|cordis-wasm fresh fixture A：failures + timers + doctest|test:cordis-wasm/failures test:cordis-wasm/timers doc:cordis-wasm"
  "wasm-f-b|cordis-wasm fresh fixture B：events|test:cordis-wasm/events"
  "wasm-f-c|cordis-wasm fresh fixture C：parity + lib + host + resolver|test:cordis-wasm/parity lib:cordis-wasm test:cordis-wasm/host test:cordis-wasm/resolver"
  "wasm-f-d|cordis-wasm fresh fixture D：services + dynamic|test:cordis-wasm/services test:cordis-wasm/dynamic"
  "wasm-f-e|cordis-wasm fresh fixture E：adapter + reload|test:cordis-wasm/adapter test:cordis-wasm/reload"
)
# clippy 两个并行 job 的包集合（合起来 == workspace 全部成员）
CLIPPY_FAST_PKGS="cordis-core cordis-core-macros cordis-loader cordis-plugin-logger-console cordis-plugin-timer cordis-plugin-group cordis-plugin-include cordis-plugin-hmr cordis-plugin-store dsh-core dsh-provider-echo dsh-transport-ureq"
CLIPPY_WASM_PKGS="cordis-runtime cordis-wasm rscordis"

pass=0
fail=0
ok() { echo "PASS $*"; pass=$((pass + 1)); }
ng() { echo "FAIL $*"; fail=$((fail + 1)); }

usage() {
  echo "用法：bash scripts/check-test-shards.sh check | emit-matrix test|fresh | emit-clippy fast|wasm"
}

# 解析选择子 token -> sk_kind / sk_pkg / sk_name / sk_wasm（0/1）
parse_selector() {
  local tok="$1" rest
  sk_kind=""
  sk_pkg=""
  sk_name=""
  sk_wasm=0
  case "$tok" in
    *#wasm)
      sk_wasm=1
      tok="${tok%#wasm}"
      ;;
  esac
  sk_kind="${tok%%:*}"
  rest="${tok#*:}"
  case "$rest" in
    */*) sk_pkg="${rest%%/*}"; sk_name="${rest#*/}" ;;
    *) sk_pkg="$rest"; sk_name="" ;;
  esac
}

selector_id() { local tok="$1"; printf '%s' "${tok%#wasm}"; }

# 批次命令串的「全部执行 + 汇总失败」外壳（PR #111 收尾；判据 15 逐字锁）：
#   - 不是 && 短路链：首条失败不会让后续命令不执行，同批其它失败也看得到；
#   - 每条命令包在 `t <序号> cargo ...` 里：t() 在单条失败时累计计数并打印失败命令（::error::），
#     不中断后续命令；
#   - 全部跑完后计数非 0 就 exit 1（该 step 红），0 则正常结束。
#   仍是一条 run / 一个 job（不拆 job、不加 step）。
CMD_PROLOGUE='f=0; t(){ n=$1; shift; $@ || { f=$((f+1)); echo ::error::命令 $n 失败: $*; }; }; '
CMD_EPILOGUE='if [ $f -ne 0 ]; then echo 本批有 $f 条命令失败（其余命令已全部执行）; exit 1; fi'

# 由一组选择子拼出该批次的命令串（顺序确定；与 ci.yml 的 matrix cmd 逐字一致）
build_cmd() {
  local -a toks=("$@") keys=()
  local -A has_lib=() has_doc=() bins=() tests=() exs=()
  local t key out="" cmd flag sel b tt e pkg wasm n=0
  for t in "${toks[@]}"; do
    parse_selector "$t"
    wasm=0
    [ "$sk_wasm" = 1 ] && wasm=1
    key="${sk_pkg}#$wasm"
    if [ -z "${has_lib[$key]+x}" ]; then
      keys+=("$key")
      has_lib[$key]=0
      has_doc[$key]=0
      bins[$key]=""
      tests[$key]=""
      exs[$key]=""
    fi
    case "$sk_kind" in
      lib) has_lib[$key]=1 ;;
      doc) has_doc[$key]=1 ;;
      bin) bins[$key]="${bins[$key]:+${bins[$key]} }$sk_name" ;;
      test) tests[$key]="${tests[$key]:+${tests[$key]} }$sk_name" ;;
      example) exs[$key]="${exs[$key]:+${exs[$key]} }$sk_name" ;;
    esac
  done
  for key in "${keys[@]}"; do
    pkg="${key%#*}"
    wasm="${key##*#}"
    flag=""
    [ "$wasm" = 1 ] && flag=" --features wasm"
    sel=""
    [ "${has_lib[$key]}" = 1 ] && sel="$sel --lib"
    for b in ${bins[$key]:-}; do sel="$sel --bin $b"; done
    for tt in ${tests[$key]:-}; do sel="$sel --test $tt"; done
    if [ -n "$sel" ]; then
      cmd="cargo test -p $pkg$flag$sel"
      n=$((n + 1))
      out="${out}t $n $cmd; "
    fi
    if [ "${has_doc[$key]}" = 1 ]; then
      cmd="cargo test -p $pkg$flag --doc"
      n=$((n + 1))
      out="${out}t $n $cmd; "
    fi
    for e in ${exs[$key]:-}; do
      cmd="cargo build -p $pkg$flag --example $e"
      n=$((n + 1))
      out="${out}t $n $cmd; "
    done
  done
  printf '%s%s%s' "$CMD_PROLOGUE" "$out" "$CMD_EPILOGUE"
}

# 由 TABLE 选择子**独立**推算本批应有的 cargo 命令数（不调用 build_cmd，避免用同一份实现自证）：
# 每个 (pkg#wasm) 键：有 lib/bin/test 任一 → 1 条；有 doc → 1 条；每个 example → 1 条。
# ⚠ 改 build_cmd 的 (pkg#wasm) 分组 / 命令合成规则时，必须同步改这里（两边是同一套分组规则的镜像）。
expected_cmd_count() {
  local -A has_cmd=() has_doc=() n_ex=()
  local -a keys=()
  local t key wasm total=0
  for t in "$@"; do
    parse_selector "$t"
    wasm=0
    [ "$sk_wasm" = 1 ] && wasm=1
    key="${sk_pkg}#$wasm"
    if [ -z "${has_cmd[$key]+x}" ]; then
      keys+=("$key")
      has_cmd[$key]=0
      has_doc[$key]=0
      n_ex[$key]=0
    fi
    case "$sk_kind" in
      lib | bin | test) has_cmd[$key]=1 ;;
      doc) has_doc[$key]=1 ;;
      example) n_ex[$key]=$((n_ex[$key] + 1)) ;;
    esac
  done
  for key in "${keys[@]}"; do
    total=$((total + has_cmd[$key] + has_doc[$key] + n_ex[$key]))
  done
  printf '%s' "$total"
}

# 输出 matrix include 行（10 空格缩进，与 ci.yml 的 include 项逐字一致）
emit_matrix() {
  local mode="$1"
  local -a lines=() sels
  local line name label rest
  if [ "$mode" = test ]; then
    lines=("${TABLE_TEST[@]}")
  else
    lines=("${TABLE_FRESH[@]}")
  fi
  for line in "${lines[@]}"; do
    name="${line%%|*}"
    rest="${line#*|}"
    label="${rest%%|*}"
    rest="${rest#*|}"
    read -r -a sels <<<"$rest"
    printf '          - {name: "%s", label: "%s", cmd: "%s"}\n' "$name" "$label" "$(build_cmd "${sels[@]}")"
  done
}

emit_clippy() {
  local mode="$1" pkgs="" out="" p
  if [ "$mode" = fast ]; then pkgs="$CLIPPY_FAST_PKGS"; else pkgs="$CLIPPY_WASM_PKGS"; fi
  for p in $pkgs; do out="$out -p $p"; done
  printf 'cargo clippy%s --all-targets -- -D warnings' "$out"
}

# ── ci.yml 解析助手 ─────────────────────────────────────────────────────────────
job_block() {
  local job="$1"
  [ -f "$ci" ] || return 0
  awk -v job="$job" '
    $0 ~ "^  " job ":$" { inb = 1; print; next }
    inb && /^  [A-Za-z0-9_.-]+:/ { exit }
    inb { print }
  ' "$ci"
}
job_ids() {
  [ -f "$ci" ] || return 0
  awk '/^jobs:/ { j = 1; next } j && /^  [a-z][a-z0-9-]*:$/ { s = $0; sub(/^  /, "", s); sub(/:$/, "", s); print s }' "$ci" | sort | tr '\n' ' '
}
job_step() {
  local block="$1" want="$2"
  printf '%s\n' "$block" | awk -v want="$want" '
    /^      - / { n++; if (n == want) { print; inb = 1; next } inb = 0; next }
    inb { print }
  '
}
job_step_count() { printf '%s\n' "$1" | grep -cE '^      - ' || true; }
job_keys() { printf '%s\n' "$1" | grep -oE '^    [A-Za-z0-9_-]+:' | sed 's/^ *//; s/:$//' | sort | tr '\n' ' '; }
step_keys() {
  {
    printf '%s\n' "$1" | grep -oE '^      - [A-Za-z0-9_-]+:' | sed 's/^      - //; s/:$//'
    printf '%s\n' "$1" | grep -oE '^        [A-Za-z0-9_-]+:' | sed 's/^ *//; s/:$//'
  } | sort | tr '\n' ' '
}
code_line_count() { printf '%s\n' "$1" | grep -vE '^[[:space:]]*(#|$)' | wc -l | tr -d ' '; }
count_line() { printf '%s\n' "$1" | grep -cxF -- "$2" || true; }
count_ci() { [ -f "$ci" ] || { echo 0; return; }; grep -cxF -- "$1" "$ci" || true; }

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
toml_names() {
  awk -v sec="$2" '
    $0 ~ "^\\[\\[" sec "\\]\\]" { inb = 1; next }
    inb && /^\[/ { inb = 0 }
    inb && /^name[[:space:]]*=/ { s = $0; sub(/^name[[:space:]]*=[[:space:]]*"/, "", s); sub(/".*/, "", s); print s }
  ' "$1/Cargo.toml"
}

cmd_check() {
  local b p d n s m f seen missing unknown dup line name label rest tok i ns st kk pkg dir
  local actual_test actual_fresh expected_test expected_fresh
  local inv_lib=0 inv_doc=0 inv_test=0 inv_bin=0 inv_ex=0
  local -a raw_members member_paths member_names test_lines fresh_lines
  local -a inv_order
  local -A inv=() cov=() fcov=() fresh_expect=() cfast=() cwasm=()

  echo "# 测试覆盖守卫：scripts/check-test-shards.sh check（目标粒度批次表 <-> workspace 目标清单 <-> ci.yml 结构）"
  echo "# 批次表（唯一来源：本脚本顶部）："
  for line in "${TABLE_TEST[@]}"; do
    printf '#   test : %s\n' "${line%%|*}"
  done
  for line in "${TABLE_FRESH[@]}"; do
    printf '#   fresh: %s\n' "${line%%|*}"
  done
  echo

  # ── 1. workspace 成员 ──
  mapfile -t raw_members < <(read_member_paths)
  member_paths=()
  member_names=()
  local members_clean=1
  local globs="" dup_members=""
  if [ "${#raw_members[@]}" -eq 0 ]; then
    ng "根 Cargo.toml 里解析不到 [workspace].members（空集不静默跳过）"
    members_clean=0
  else
    for d in "${raw_members[@]}"; do
      case "$d" in
        *\** | *\?* | *\[*) globs="$globs $d"; members_clean=0; continue ;;
      esac
      if [ ! -f "$d/Cargo.toml" ]; then ng "workspace 成员目录 $d 里没有 Cargo.toml"; members_clean=0; continue; fi
      n="$(member_crate_name "$d")"
      if [ -z "$n" ]; then ng "workspace 成员 $d 的 Cargo.toml 里读不到 [package].name"; members_clean=0; continue; fi
      seen=0
      for m in "${member_names[@]}"; do [ "$m" = "$n" ] && seen=1; done
      if [ "$seen" = 1 ]; then dup_members="$dup_members $n"; members_clean=0; continue; fi
      member_paths+=("$d")
      member_names+=("$n")
    done
    [ -n "$globs" ] && ng "根 Cargo.toml 的 [workspace].members 里出现 glob（$globs）：本守卫不展开 glob，请把成员路径写全"
    [ -n "$dup_members" ] && ng "根 Cargo.toml 的 [workspace].members 里有重复成员：$dup_members"
    if [ "$members_clean" = 1 ]; then
      ok "workspace 成员：${#member_names[@]} 个（路径写全、无 glob、无重复）"
    fi
  fi

  # ── 2. 目标清单（文件系统 + 成员 Cargo.toml 派生） ──
  for i in "${!member_names[@]}"; do
    pkg="${member_names[$i]}"
    dir="${member_paths[$i]}"
    [ -f "$dir/src/lib.rs" ] || { ng "成员 $pkg 没有 src/lib.rs（lib / doc 目标不存在）"; continue; }
    inv["lib:$pkg"]=1
    inv_lib=$((inv_lib + 1))
    inv["doc:$pkg"]=1
    inv_doc=$((inv_doc + 1))
    local nbin=0
    while IFS= read -r n; do
      if [ -n "$n" ] && [ -z "${inv[bin:$pkg/$n]+x}" ]; then inv["bin:$pkg/$n"]=1; inv_bin=$((inv_bin + 1)); fi
      nbin=1
    done < <(toml_names "$dir" bin)
    if [ "$nbin" = 0 ] && [ -f "$dir/src/main.rs" ] && [ -z "${inv[bin:$pkg/$pkg]+x}" ]; then
      inv["bin:$pkg/$pkg"]=1
      inv_bin=$((inv_bin + 1))
    fi
    while IFS= read -r n; do
      if [ -n "$n" ] && [ -z "${inv[example:$pkg/$n]+x}" ]; then inv["example:$pkg/$n"]=1; inv_ex=$((inv_ex + 1)); fi
    done < <(toml_names "$dir" example)
    for tok in "$dir"/examples/*.rs; do
      [ -f "$tok" ] || continue
      n="$(basename "$tok" .rs)"
      if [ -z "${inv[example:$pkg/$n]+x}" ]; then inv["example:$pkg/$n"]=1; inv_ex=$((inv_ex + 1)); fi
    done
    for tok in "$dir"/tests/*.rs; do
      [ -f "$tok" ] || continue
      n="$(basename "$tok" .rs)"
      if [ -z "${inv[test:$pkg/$n]+x}" ]; then inv["test:$pkg/$n"]=1; inv_test=$((inv_test + 1)); fi
    done
  done
  mapfile -t inv_order < <(printf '%s\n' "${!inv[@]}" | sort)
  if [ "${#inv_order[@]}" -gt 0 ]; then
    ok "目标清单：${#member_names[@]} 个成员共 ${#inv_order[@]} 个目标（lib / doc / tests/*.rs / bin / example），由文件系统 + Cargo.toml 派生"
  else
    ng "目标清单为空（成员解析失败？）"
  fi

  # ── 3/4/5. TABLE_TEST：语法 / 存在 / 恰好一次 / #wasm 白名单 ──
  test_lines=("${TABLE_TEST[@]}")
  local table_ok=1
  for line in "${test_lines[@]}"; do
    name="${line%%|*}"
    rest="${line#*|}"
    label="${rest%%|*}"
    rest="${rest#*|}"
    [ -n "$name" ] || { ng "TABLE_TEST 里有一行缺 group_name"; table_ok=0; }
    [ -n "$label" ] || { ng "TABLE_TEST 的批次 $name 缺 label"; table_ok=0; }
    [ -n "$rest" ] || { ng "TABLE_TEST 的批次 $name 没有选择子"; table_ok=0; }
    for tok in $rest; do
      parse_selector "$tok"
      case "$sk_kind" in
        lib | doc) [ -z "$sk_name" ] || { ng "选择子 $tok 的 kind=$sk_kind 不该带 /name"; table_ok=0; } ;;
        bin | test | example) [ -n "$sk_name" ] || { ng "选择子 $tok 缺 /name"; table_ok=0; } ;;
        *) ng "选择子 $tok 的 kind=$sk_kind 不认识（只许 lib/bin/test/doc/example）"; table_ok=0 ;;
      esac
      sid="$sk_kind:$sk_pkg"
      if [ -n "$sk_name" ]; then sid="$sid/$sk_name"; fi
      if [ "$sk_wasm" = 1 ] && [ "$sk_pkg" != "cordis-runtime" ]; then
        ng "选择子 $tok 带了 #wasm，但只有 cordis-runtime 允许 --features wasm"
        table_ok=0
      fi
      if [ -z "${inv[$sid]+x}" ]; then
        ng "选择子 $tok 指向的目标 $sid 不在目标清单里（拼错 / 改名 / 删文件后残留？）"
        table_ok=0
      fi
      if [ -z "${cov[$sid]+x}" ]; then cov[$sid]=0; fi
      cov[$sid]=$((cov[$sid] + 1))
    done
  done
  local gdup=0
  for line in "${test_lines[@]}"; do
    name="${line%%|*}"
    local cnt=0
    for p in "${test_lines[@]}"; do
      [ "${p%%|*}" = "$name" ] && cnt=$((cnt + 1))
    done
    if [ "$cnt" -gt 1 ]; then ng "TABLE_TEST 里 group 名 $name 出现 $cnt 次（应唯一）"; gdup=1; fi
  done
  if [ "$table_ok" = 1 ] && [ "$gdup" = 0 ]; then
    ok "TABLE_TEST 的 ${#test_lines[@]} 个批次：选择子语法合法、引用的目标都在清单里、group 名唯一"
  fi

  missing=""
  dup=""
  unknown=""
  for sid in "${inv_order[@]}"; do
    [ "$sid" = "example:cordis-runtime/wasm_host" ] && continue
    if [ -z "${cov[$sid]+x}" ]; then missing="$missing $sid"; continue; fi
    if [ "${cov[$sid]}" -gt 1 ]; then dup="$dup $sid x${cov[$sid]}"; fi
  done
  for sid in "${!cov[@]}"; do
    [ -n "${inv[$sid]+x}" ] || unknown="$unknown $sid"
    if [ "$sid" = "example:cordis-runtime/wasm_host" ]; then
      ng "example:cordis-runtime/wasm_host 由 wasm-host job 覆盖，不应出现在 TABLE_TEST 里（会重复跑）"
    fi
  done
  if [ -z "$missing" ]; then
    ok "覆盖完整：目标清单里除 wasm_host 示例外的全部 ${#inv_order[@]} 个已列目标都被 TABLE_TEST 覆盖"
  else
    ng "TABLE_TEST 漏了目标：$missing —— 新 tests/*.rs / 新 bin / 新 example 必须进表（否则 CI 红，不静默漏测）"
  fi
  if [ -z "$dup" ]; then
    ok "TABLE_TEST 里每个目标恰好出现一次（不重复跑；多塞同目标会红）"
  else
    ng "TABLE_TEST 里有目标出现多次：$dup"
  fi
  if [ -n "$unknown" ]; then
    ng "TABLE_TEST 里出现清单外的目标：$unknown"
  fi

  # ── 6. TABLE_FRESH == TABLE_TEST 里的 cordis-wasm 目标集合 ──
  for line in "${test_lines[@]}"; do
    rest="${line#*|}"
    rest="${rest#*|}"
    for tok in $rest; do
      parse_selector "$tok"
      [ "$sk_pkg" = "cordis-wasm" ] || continue
      sid="$sk_kind:$sk_pkg"
      if [ -n "$sk_name" ]; then sid="$sid/$sk_name"; fi
      fresh_expect[$sid]=1
    done
  done
  fresh_lines=("${TABLE_FRESH[@]}")
  local fresh_ok=1 n_fresh_test=0 n_fresh_lib=0 n_fresh_doc=0
  for line in "${fresh_lines[@]}"; do
    name="${line%%|*}"
    rest="${line#*|}"
    label="${rest%%|*}"
    rest="${rest#*|}"
    if [ -z "$name" ] || [ -z "$label" ] || [ -z "$rest" ]; then
      ng "TABLE_FRESH 的批次 $name 缺 name/label/选择子"
      fresh_ok=0
    fi
    for tok in $rest; do
      parse_selector "$tok"
      case "$sk_kind" in
        lib) n_fresh_lib=$((n_fresh_lib + 1)) ;;
        doc) n_fresh_doc=$((n_fresh_doc + 1)) ;;
        test) n_fresh_test=$((n_fresh_test + 1)) ;;
        *) ng "TABLE_FRESH 的选择子 $tok 只能是 lib/doc/test（cordis-wasm 的测试目标）"; fresh_ok=0 ;;
      esac
      if [ "$sk_pkg" != "cordis-wasm" ]; then
        ng "TABLE_FRESH 的选择子 $tok 不是 cordis-wasm（第二遍只重跑 cordis-wasm）"
        fresh_ok=0
      fi
      sid="$sk_kind:$sk_pkg"
      if [ -n "$sk_name" ]; then sid="$sid/$sk_name"; fi
      if [ -z "${fresh_expect[$sid]+x}" ]; then
        ng "TABLE_FRESH 的选择子 $tok 不在 TABLE_TEST 的 cordis-wasm 目标集合里"
        fresh_ok=0
      fi
      if [ -z "${fcov[$sid]+x}" ]; then fcov[$sid]=0; fi
      fcov[$sid]=$((fcov[$sid] + 1))
    done
  done
  local fmissing="" fdup="" fextra="" fcnt_bad=0
  for sid in "${!fresh_expect[@]}"; do
    if [ -z "${fcov[$sid]+x}" ]; then fmissing="$fmissing $sid"; fi
    if [ -n "${fcov[$sid]+x}" ] && [ "${fcov[$sid]}" -gt 1 ]; then fdup="$fdup $sid"; fi
  done
  for sid in "${!fcov[@]}"; do
    if [ -z "${fresh_expect[$sid]+x}" ]; then fextra="$fextra $sid"; fi
    if [ "${fcov[$sid]}" -ne 1 ]; then fcnt_bad=1; fi
  done
  if [ -z "$fmissing" ] && [ -z "$fdup" ] && [ -z "$fextra" ] && [ "$fresh_ok" = 1 ] && [ "$fcnt_bad" = 0 ]; then
    ok "TABLE_FRESH：${#fresh_lines[@]} 个批次恰好覆盖 TABLE_TEST 里 cordis-wasm 的 ${#fresh_expect[@]} 个目标各一遍（提交 fixture + 新构建 fixture 两遍都在）"
  else
    ng "TABLE_FRESH 不对：漏[$fmissing] 重[$fdup] 多[$fextra]"
  fi

  # ── 2b. cargo metadata 交叉核对（PATH 里有 cargo 时） ──
  if command -v cargo >/dev/null 2>&1; then
    local parsed_dirs meta_dirs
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
    echo "INFO PATH 里没有 cargo：跳过 cargo metadata 交叉核对（成员集合来自根 Cargo.toml 的 [workspace].members）"
  fi

  # ── 7. ci.yml env（只省调试信息 / 增量，不改测试语义） ──
  if [ ! -f "$ci" ]; then
    ng "找不到 $ci"
  fi
  local env_bad=0
  [ "$(count_ci '  CARGO_INCREMENTAL: "0"')" -eq 1 ] || { ng "ci.yml 顶层 env 缺整行 CARGO_INCREMENTAL: \"0\"（或出现多次）"; env_bad=1; }
  [ "$(count_ci '  CARGO_PROFILE_DEV_DEBUG: "0"')" -eq 1 ] || { ng "ci.yml 顶层 env 缺整行 CARGO_PROFILE_DEV_DEBUG: \"0\"（或出现多次）"; env_bad=1; }
  [ "$env_bad" = 0 ] && ok "ci.yml 顶层 env：CARGO_INCREMENTAL / CARGO_PROFILE_DEV_DEBUG 都是 \"0\"（只省调试信息与增量，不改测试集合）"

  # ── 9. 全局禁用项（YAML if:/continue-on-error: 键、非注释行里的跳测试开关） ──
  local bad_keys bad_tokens
  bad_keys="$(grep -nE '^[[:space:]]+(if|continue-on-error):' "$ci" || true)"
  if [ -z "$bad_keys" ]; then
    ok "ci.yml 里没有 YAML 的 if: / continue-on-error: 键（挂条件 / 容错绕过全红）"
  else
    ng "ci.yml 里出现 YAML 的 if: / continue-on-error: 键：$(printf '%s' "$bad_keys" | head -3 | tr '\n' ' ')"
  fi
  bad_tokens="$(grep -vE '^[[:space:]]*#' "$ci" | grep -nE '(^|[[:space:]])(--no-run|--skip|--exclude|--release|--ignored)([[:space:]]|$)' || true)"
  if [ -z "$bad_tokens" ]; then
    ok "ci.yml 的非注释行里没有 --no-run / --skip / --exclude / --release / --ignored 开关"
  else
    ng "ci.yml 的非注释行里出现被禁开关：$(printf '%s' "$bad_tokens" | head -3 | tr '\n' ' ')"
  fi

  # ── 10. job 集合 / job 级与 step 级键白名单 ──
  local expect_jobs="clippy-fast clippy-wasm gates guest-sdk test test-fresh wasm-host "
  if [ "$(job_ids)" = "$expect_jobs" ]; then
    ok "job 集合恰为 gates / clippy-fast / clippy-wasm / guest-sdk / wasm-host / test / test-fresh（7 个）"
  else
    ng "ci.yml 的 job 集合不对：实际「$(job_ids)」应「$expect_jobs」"
  fi
  local jk_bad="" sk_bad="" jname jb st k want_n
  for jname in gates clippy-fast clippy-wasm guest-sdk test test-fresh wasm-host; do
    jb="$(job_block "$jname")"
    if [ -z "$jb" ]; then ng "ci.yml 里没有 job 块 $jname"; continue; fi
    case "$jname" in
      test) local want_jk="name runs-on steps strategy " ;;
      test-fresh) local want_jk="name runs-on steps strategy " ;;
      *) local want_jk="name runs-on steps " ;;
    esac
    [ "$(job_keys "$jb")" = "$want_jk" ] || jk_bad="$jk_bad $jname 键={$(job_keys "$jb")}"
    case "$jname" in
      gates) want_n=17 ;;
      clippy-fast) want_n=5 ;;
      clippy-wasm) want_n=4 ;;
      guest-sdk) want_n=3 ;;
      wasm-host) want_n=7 ;;
      test) want_n=4 ;;
      test-fresh) want_n=7 ;;
    esac
    [ "$(job_step_count "$jb")" -eq "$want_n" ] || jk_bad="$jk_bad $jname 步数=$(job_step_count "$jb")≠$want_n"
    for ((i = 1; i <= $(job_step_count "$jb"); i++)); do
      st="$(job_step "$jb" "$i")"
      for k in $(step_keys "$st"); do
        case "$k" in
          uses | name | run | id | env | with) ;;
          *) sk_bad="$sk_bad $jname:$k" ;;
        esac
      done
    done
  done
  if [ -z "$jk_bad" ]; then
    ok "job 级键与步数白名单：job 级键只有 name / runs-on / steps（test 与 test-fresh 另加 strategy；test-fresh 的 CORDIS_WASM_FIXTURE_DIR 在矩阵 test 步的 env 上），步数固定（gates 17 / clippy-fast 5 / clippy-wasm 4 / guest-sdk 3 / wasm-host 7 / test 4 / test-fresh 7）—— job 级 if / continue-on-error / 加步都红"
  else
    ng "job 级键不在白名单：$jk_bad"
  fi
  if [ -z "$sk_bad" ]; then
    ok "step 级键白名单：所有 step 的键都在 uses / name / run / id / env / with 里（if / continue-on-error / shell 等会红）"
  else
    ng "step 级键不在白名单：$sk_bad"
  fi

  # ── 8. matrix 产物：ci.yml 的 include 行必须逐行等于 emit-matrix 的输出 ──
  expected_test="$(emit_matrix test)"
  expected_fresh="$(emit_matrix fresh)"
  actual_test="$(printf '%s\n' "$(job_block test)" | grep -E '^          - \{name: ')"
  actual_fresh="$(printf '%s\n' "$(job_block test-fresh)" | grep -E '^          - \{name: ')"
  if [ "$actual_test" = "$expected_test" ]; then
    ok "matrix(test)：ci.yml 的 include 行逐字等于 emit-matrix test（批次表 <-> 矩阵产物闭环）"
  else
    ng "matrix(test) 与 emit-matrix test 不一致（矩阵被改 / 被塞参数？）："
    diff <(printf '%s\n' "$expected_test") <(printf '%s\n' "$actual_test") | head -8 | sed 's/^/    /' || true
  fi
  if [ "$actual_fresh" = "$expected_fresh" ]; then
    ok "matrix(test-fresh)：ci.yml 的 include 行逐字等于 emit-matrix fresh"
  else
    ng "matrix(test-fresh) 与 emit-matrix fresh 不一致："
    diff <(printf '%s\n' "$expected_fresh") <(printf '%s\n' "$actual_fresh") | head -8 | sed 's/^/    /' || true
  fi

  # ── 8b. emitted cmd 回读：flag 计数 == TABLE 选择子计数（生成器改坏也红） ──
  local n_lib_sel=0 n_doc_sel=0 n_test_sel=0 n_bin_sel=0 n_ex_sel=0 n_wasm_sel=0
  local -A wpair=()
  for line in "${test_lines[@]}"; do
    rest="${line#*|}"
    rest="${rest#*|}"
    for tok in $rest; do
      parse_selector "$tok"
      case "$sk_kind" in
        lib) n_lib_sel=$((n_lib_sel + 1)) ;;
        doc) n_doc_sel=$((n_doc_sel + 1)) ;;
        test) n_test_sel=$((n_test_sel + 1)) ;;
        bin) n_bin_sel=$((n_bin_sel + 1)) ;;
        example) n_ex_sel=$((n_ex_sel + 1)) ;;
      esac
      if [ "$sk_wasm" = 1 ]; then wpair[$sk_pkg]=1; fi
    done
  done
  n_wasm_sel=${#wpair[@]}
  local f_lib f_doc f_test f_bin f_ex f_wasm f2_lib f2_doc f2_test f2_bin f2_ex f2_wasm rb_bad=""
  f_lib=$(printf '%s\n' "$expected_test" | grep -o -- '--lib' | wc -l | tr -d ' ')
  f_doc=$(printf '%s\n' "$expected_test" | grep -o -- '--doc' | wc -l | tr -d ' ')
  f_test=$(printf '%s\n' "$expected_test" | grep -o -- '--test ' | wc -l | tr -d ' ')
  f_bin=$(printf '%s\n' "$expected_test" | grep -o -- '--bin ' | wc -l | tr -d ' ')
  f_ex=$(printf '%s\n' "$expected_test" | grep -o -- '--example ' | wc -l | tr -d ' ')
  f_wasm=$(printf '%s\n' "$expected_test" | grep -o -- '--features wasm' | wc -l | tr -d ' ')
  [ "$f_lib" = "$n_lib_sel" ] || rb_bad="$rb_bad test 矩阵 --lib=$f_lib 应 $n_lib_sel;"
  [ "$f_doc" = "$n_doc_sel" ] || rb_bad="$rb_bad test 矩阵 --doc=$f_doc 应 $n_doc_sel;"
  [ "$f_test" = "$n_test_sel" ] || rb_bad="$rb_bad test 矩阵 --test=$f_test 应 $n_test_sel;"
  [ "$f_bin" = "$n_bin_sel" ] || rb_bad="$rb_bad test 矩阵 --bin=$f_bin 应 $n_bin_sel;"
  [ "$f_ex" = "$n_ex_sel" ] || rb_bad="$rb_bad test 矩阵 --example=$f_ex 应 $n_ex_sel;"
  [ "$f_wasm" = "$n_wasm_sel" ] || rb_bad="$rb_bad test 矩阵 --features wasm=$f_wasm 应 $n_wasm_sel;"
  [ "$n_lib_sel" = "${#member_names[@]}" ] || rb_bad="$rb_bad lib 选择子 $n_lib_sel 应 = 成员数 ${#member_names[@]};"
  [ "$n_doc_sel" = "${#member_names[@]}" ] || rb_bad="$rb_bad doc 选择子 $n_doc_sel 应 = 成员数 ${#member_names[@]};"
  [ "$n_test_sel" = "$inv_test" ] || rb_bad="$rb_bad test 选择子 $n_test_sel 应 = 清单 tests/*.rs 数 $inv_test;"
  [ "$n_bin_sel" = "$inv_bin" ] || rb_bad="$rb_bad bin 选择子 $n_bin_sel 应 = 清单 bin 数 $inv_bin;"
  [ "$n_ex_sel" = "$((inv_ex - 1))" ] || rb_bad="$rb_bad example 选择子 $n_ex_sel 应 = 清单 example 数 $inv_ex - 1（wasm_host 由 wasm-host job 覆盖）;"
  f2_lib=$(emit_matrix fresh | grep -o -- '--lib' | wc -l | tr -d ' ')
  f2_doc=$(emit_matrix fresh | grep -o -- '--doc' | wc -l | tr -d ' ')
  f2_test=$(emit_matrix fresh | grep -o -- '--test ' | wc -l | tr -d ' ')
  f2_bin=$(emit_matrix fresh | grep -o -- '--bin ' | wc -l | tr -d ' ')
  f2_ex=$(emit_matrix fresh | grep -o -- '--example ' | wc -l | tr -d ' ')
  f2_wasm=$(emit_matrix fresh | grep -o -- '--features wasm' | wc -l | tr -d ' ')
  if [ "$f2_lib" = "$n_fresh_lib" ] && [ "$f2_doc" = "$n_fresh_doc" ] && [ "$f2_test" = "$n_fresh_test" ] && [ "$f2_bin" = 0 ] && [ "$f2_ex" = 0 ] && [ "$f2_wasm" = 0 ]; then
    :
  else
    rb_bad="$rb_bad fresh 矩阵 flag 计数不对（--lib=$f2_lib --doc=$f2_doc --test=$f2_test --bin=$f2_bin --example=$f2_ex --features wasm=$f2_wasm）;"
  fi
  if [ -z "$rb_bad" ]; then
    ok "emitted cmd 回读：test 矩阵 --lib=$f_lib / --doc=$f_doc / --test=$f_test / --bin=$f_bin / --example=$f_ex / --features wasm=$f_wasm 与 TABLE_TEST 选择子计数一致（并 = 清单数：成员 ${#member_names[@]} / tests $inv_test / bin $inv_bin / example $inv_ex）；fresh 矩阵 --lib=$f2_lib / --doc=$f2_doc / --test=$f2_test / --features wasm=$f2_wasm"
  else
    ng "emitted cmd 回读不对（生成器改坏 / 漏 flag？）：$rb_bad"
  fi

  # ── 8c. matrix cmd 的「全部执行 + 汇总失败」外壳（判据 15） ──
  local wrap_bad="" wline wname wcmd wsel_line wexpect wbody wcount wnums wcargo wkind wl wlines
  local -a wsels=() wsrc=()
  for wkind in test fresh; do
    if [ "$wkind" = test ]; then
      wsrc=("${TABLE_TEST[@]}")
      wlines="$actual_test"
    else
      wsrc=("${TABLE_FRESH[@]}")
      wlines="$actual_fresh"
    fi
    while IFS= read -r wline; do
      [ -n "$wline" ] || continue
      wname=$(printf '%s\n' "$wline" | sed -n 's/^ *- {name: "\([^"]*\)", label: "[^"]*", cmd: "\(.*\)"}$/\1/p')
      wcmd=$(printf '%s\n' "$wline" | sed -n 's/^ *- {name: "\([^"]*\)", label: "[^"]*", cmd: "\(.*\)"}$/\2/p')
      if [ -z "$wname" ] || [ -z "$wcmd" ]; then
        wrap_bad="$wrap_bad $wkind:include 行解析不出 name/cmd;"
        continue
      fi
      wsel_line=""
      for wl in "${wsrc[@]}"; do
        [ "${wl%%|*}" = "$wname" ] && wsel_line="$wl"
      done
      if [ -z "$wsel_line" ]; then
        wrap_bad="$wrap_bad $wkind:$wname 不在对应 TABLE;"
        continue
      fi
      rest="${wsel_line#*|}"
      rest="${rest#*|}"
      read -r -a wsels <<<"$rest"
      wexpect=$(expected_cmd_count "${wsels[@]}")
      case "$wcmd" in
        "$CMD_PROLOGUE"*) ;;
        *) wrap_bad="$wrap_bad $wkind:$wname 缺「全部执行 + 汇总失败」外壳开头（CMD_PROLOGUE）;" ;;
      esac
      case "$wcmd" in
        *"$CMD_EPILOGUE") ;;
        *) wrap_bad="$wrap_bad $wkind:$wname 缺外壳结尾（非 0 退出：CMD_EPILOGUE）;" ;;
      esac
      case "$wcmd" in
        *'&&'*) wrap_bad="$wrap_bad $wkind:$wname 仍含 && 短路链;" ;;
      esac
      wbody="${wcmd#"$CMD_PROLOGUE"}"
      wbody="${wbody%"$CMD_EPILOGUE"}"
      if ! [[ "$wbody" =~ ^(t[[:space:]][0-9]+[[:space:]]cargo[[:space:]](test|build)[[:space:]][^;]*;[[:space:]])+$ ]]; then
        wrap_bad="$wrap_bad $wkind:$wname 正文不是「t <序号> cargo test|build ...; 」的命令序列;"
        continue
      fi
      wcount=$(printf '%s\n' "$wbody" | grep -oE 't [0-9]+ cargo (test|build)' | wc -l | tr -d ' ')
      wcargo=$(printf '%s' "$wbody" | grep -oE 'cargo (test|build)' | wc -l | tr -d ' ')
      wnums=$(printf '%s\n' "$wbody" | grep -oE 't [0-9]+ cargo (test|build)' | awk '{print $2}' | tr '\n' ' ')
      if [ "$wcount" != "$wexpect" ]; then
        wrap_bad="$wrap_bad $wkind:$wname 命令数 $wcount ≠ 应有 $wexpect;"
      fi
      if [ "$wcargo" != "$wcount" ]; then
        wrap_bad="$wrap_bad $wkind:$wname 有没包进 t() 的 cargo 命令（cargo 数 $wcargo ≠ t 数 $wcount）;"
      fi
      if [ "$wnums" != "$(seq 1 "$wcount" | tr '\n' ' ')" ]; then
        wrap_bad="$wrap_bad $wkind:$wname 序号不是从 1 连续递增（$wnums）;"
      fi
    done <<< "$wlines"
  done
  if [ -z "$wrap_bad" ]; then
    ok "matrix cmd 外壳（判据 15）：test / test-fresh 的每批 cmd 都是「全部执行 + 汇总失败」（CMD_PROLOGUE / CMD_EPILOGUE、无 && 短路链、命令包在 t <序号> 里且序号连续），批内命令数等于按 TABLE 选择子独立推算的应有数（一条不少）"
  else
    ng "matrix cmd 的「全部执行 + 汇总失败」外壳不对：$wrap_bad"
  fi

  # 判据 15 的执行级自证（形状对不代表语义对）：直接用 CMD_PROLOGUE / CMD_EPILOGUE 在 bash -e 下实跑
  # 「t 1 false; t 2 echo AFTER;」——必须 ① 失败后仍跑到 t 2（输出含 AFTER），② 整段 exit 非 0。
  # prologue 改成吞失败（`f=0; t(){ n=$1; shift; $@; }; `）或 epilogue 去掉 exit 1，这条都会红。
  local exec_probe_out exec_probe_rc
  exec_probe_out=$(bash -e -c "$CMD_PROLOGUE"'t 1 false; t 2 echo AFTER; '"$CMD_EPILOGUE" 2>&1)
  exec_probe_rc=$?
  if [ "$exec_probe_rc" -eq 0 ] || ! grep -q 'AFTER' <<< "$exec_probe_out"; then
    ng "matrix cmd 外壳执行级自证失败：bash -e 下 t 1 false 之后没做到「继续跑 t 2（输出含 AFTER）且整段 exit 非 0」（rc=$exec_probe_rc，输出：$(printf '%s' "$exec_probe_out" | tr '\n' ' ')）"
  else
    ok "matrix cmd 外壳执行级自证：bash -e 下 t 1 false 后仍执行 t 2（输出含 AFTER）且整段 exit 非 0（rc=$exec_probe_rc）"
  fi

  # ── test / test-fresh job 结构（run 行整行 matrix.cmd；步结构与键已在上面核过） ──
  local tb="$(job_block test)" tf="$(job_block test-fresh)" wb="$(job_block wasm-host)"
  local gb="$(job_block gates)" sj="$(job_block guest-sdk)"
  local f1="" st1
  [ "$(job_step_count "$tb")" -eq 4 ] || f1="$f1 test 步数不是 4（实际 $(job_step_count "$tb")）;"
  [ "$(count_line "$tb" '        run: ${{ matrix.cmd }}')" -eq 1 ] || f1="$f1 test 的 run 行不是整行 run: matrix.cmd;"
  [ "$(count_line "$tb" '      - name: cargo test（${{ matrix.name }}）')" -eq 1 ] || f1="$f1 test 的 cargo test 步 name 不是整行;"
  [ "$(printf '%s\n' "$tb" | grep -cE '^        run:')" -eq 2 ] || f1="$f1 test 的 run: 行总数不是 2（toolchain 的 run: | + matrix.cmd）;"
  [ "$(count_line "$tb" '      fail-fast: false')" -eq 1 ] || f1="$f1 test 缺整行 fail-fast: false;"
  [ "$(count_line "$tb" '      matrix:')" -eq 1 ] || f1="$f1 test 缺整行 matrix:;"
  [ "$(count_line "$tb" '        include:')" -eq 1 ] || f1="$f1 test 缺整行 include:;"
  [ "$(count_line "$tb" '      - uses: actions/checkout@v4')" -eq 1 ] || f1="$f1 test 缺整行 checkout;"
  [ "$(count_line "$tb" '      - name: Toolchain from rust-toolchain.toml')" -eq 1 ] || f1="$f1 test 缺整行 toolchain 步;"
  [ "$(count_line "$tb" '      - name: actions/cache（cargo registry：按 Cargo.lock）')" -eq 1 ] || f1="$f1 test 缺整行 cargo registry cache 步;"
  if [ -z "$f1" ]; then
    ok "test job：4 步（checkout / toolchain / registry cache / run matrix.cmd）、run 行整行是 run: matrix.cmd、run: 总数 2、strategy 键 fail-fast+matrix"
  else
    ng "test job 结构不达标：$f1"
  fi
  f1=""
  [ "$(count_line "$tf" '          CORDIS_WASM_FIXTURE_DIR: ${{ runner.temp }}/wasm-fixtures')" -eq 1 ] || f1="$f1 test-fresh 的矩阵 test 步 env 不是整行 CORDIS_WASM_FIXTURE_DIR: runner.temp/wasm-fixtures;"
  [ "$(job_step_count "$tf")" -eq 7 ] || f1="$f1 test-fresh 步数不是 7（实际 $(job_step_count "$tf")）;"
  [ "$(count_line "$tf" '          ${{ matrix.cmd }}')" -eq 1 ] || f1="$f1 test-fresh 的矩阵命令不是 run 块里的整行 matrix.cmd;"
  [ "$(printf '%s\n' "$tf" | grep -B1 -F '          ${{ matrix.cmd }}' | head -1)" = '          fi' ] || f1="$f1 test-fresh 的 matrix.cmd 上一行不是 fi（跳过分支之后必须紧跟真命令）;"
  [ "$(count_line "$tf" '      - name: cargo test（${{ matrix.name }}）')" -eq 1 ] || f1="$f1 test-fresh 的 cargo test 步 name 不是整行;"
  [ "$(printf '%s\n' "$tf" | grep -cE '^        run:')" -eq 4 ] || f1="$f1 test-fresh 的 run: 行总数不是 4（toolchain / target add / guest 构建分支 / matrix.cmd）;"
  [ "$(count_line "$tf" '      fail-fast: false')" -eq 1 ] || f1="$f1 test-fresh 缺整行 fail-fast: false;"
  [ "$(count_line "$tf" '      - name: rustup target add wasm32-wasip2（装不上按 §9.2 降级：warning + 跳过并记录）')" -eq 1 ] || f1="$f1 test-fresh 缺整行 target add 阶梯步;"
  if [ -z "$f1" ]; then
    ok "test-fresh job：7 步（checkout / toolchain / target add 阶梯 / guest cache / guest 构建分支 / registry cache / 带 env CORDIS_WASM_FIXTURE_DIR 的 run 块：先 §9.2 target 降级分支（warning + 跳过并记录）再整行 matrix.cmd）"
  else
    ng "test-fresh job 结构不达标：$f1"
  fi

  local wpath=""
  [ "$(printf '%s\n' "$wb" | grep -B1 -F '          cargo build -p cordis-runtime --features wasm --example wasm_host' | head -1)" = '          fi' ] || wpath="wasm-host 的 cargo build 上一行不是 fi（跳过分支之后必须紧跟真命令）"
  if [ -z "$wpath" ]; then
    ok "wasm-host 正向路径：cargo build … --example wasm_host 紧跟 target 降级分支的 fi（跳过分支不会吞掉真命令）"
  else
    ng "wasm-host 正向路径被挪动：$wpath"
  fi

  # ── 10/11/12. 每道门与关键命令（整行恰 1 次） ──
  local req_missing=""
  req_check() { # $1 = 期望整行, $2 = 说明, $3 = 期望次数（缺省 1）
    local c want
    want="${3:-1}"
    c="$(count_ci "$1")"
    if [ "$c" -ne "$want" ]; then req_missing="$req_missing [$2 x$c，应 $want]"; fi
  }
  req_check '        run: cargo fmt --all -- --check' 'fmt'
  req_check '        run: cargo doc --workspace --no-deps' 'doc'
  req_check '        run: make lint-wiki' 'lint-wiki'
  req_check '        run: bash scripts/check-deps.sh' 'check-deps'
  req_check '        run: bash scripts/check-test-shards.sh check' '守卫 check'
  req_check '        run: bash scripts/check-parity-items.sh' 'parity-items'
  req_check '        run: bash scripts/check-p1-parity-items.sh' 'p1-parity-items'
  req_check '        run: bash scripts/check-p1-02-fixtures.sh' 'p1-02-fixtures（黄金样本 sha 门）'
  req_check '        run: bash scripts/check-p1-04-fixtures.sh' 'p1-04-fixtures（黄金样本 sha 门）'
  req_check '        run: python3 scripts/check-parity-refs.py' 'parity-refs'
  req_check '        run: bash scripts/check-wasm-parity-items.sh' 'wasm-parity-items'
  req_check '        run: bash scripts/check-ac09-kernel-zero-specialization.sh' 'ac09'
  req_check '          rustup component add rustfmt' 'gates 的 rustfmt 组件'
  req_check "        run: $(emit_clippy fast)" 'clippy-fast 命令'
  req_check "        run: $(emit_clippy wasm)" 'clippy-wasm 命令'
  req_check '          rustup component add clippy' 'clippy 组件（两个 job 各一）' 2
  req_check '          cd guest' 'guest sdk cd'
  req_check '          cargo test -p cordis-plugin-sdk' 'guest sdk 测试'
  req_check '          cargo build -p cordis-runtime --features wasm --example wasm_host' 'wasm_host 构建'
  req_check '          output="$(cargo run -q -p cordis-runtime --features wasm --example wasm_host 2>&1)"' 'wasm_host 运行'
  req_check '          printf '"'"'%s\n'"'"' "$output" | grep -q '"'"'helloworld'"'"'' 'wasm_host helloworld'
  req_check '      - name: rustup target add wasm32-wasip2（装不上按 §9.2 降级：warning + 跳过并记录）' 'target add 步（test-fresh + wasm-host，带 §9.2 降级）' 2
  req_check '        id: wasm-target' 'target add 步的 id（available 标志位）' 2
  req_check '          if rustup target add wasm32-wasip2; then' 'target add 的降级分支（成功路径）' 2
  req_check '            echo "available=true" >> "$GITHUB_OUTPUT"' 'target add 正向分支（写 available=true）' 2
  req_check '            echo "available=false" >> "$GITHUB_OUTPUT"' 'target add 降级分支（写 available=false）' 2
  req_check '            exit 0' '跳过分支的 exit 0（guest 构建×2 + wasm-host + test-fresh）' 4
  req_check '          if [ "${{ steps.wasm-target.outputs.available }}" != "true" ]; then' 'target 不可用时的 shell 降级分支（YAML 里仍无 if:）' 4
  req_check '            echo "wasm32-wasip2 不可用：跳过 guest 构建（§9.2 降级）"' 'guest 构建跳过记录（wasm-host + test-fresh）' 2
  req_check '            echo "::warning title=wasm target unavailable::rustup target add wasm32-wasip2 失败：按方案 §9.2 跳过 guest 构建与 wasm_host 示例（提交 fixture 的 cordis-wasm 用例在 test 矩阵里照常跑）"' 'wasm-host: target 装不上的 warning' 1
  req_check '            echo "::warning title=wasm target unavailable::rustup target add wasm32-wasip2 失败：按方案 §9.2 跳过 cordis-wasm 新 fixture 那遍（提交 fixture 那遍在 test 矩阵里照常跑）"' 'test-fresh: target 装不上的 warning' 1
  req_check '            echo "::warning title=wasm target unavailable::wasm32-wasip2 不可用 → wasm_host 示例按 §9.2 跳过并记录（提交 fixture 的 cordis-wasm 用例不受影响）"' 'wasm-host 跳过时显式 warning' 1
  req_check '            echo "::warning title=wasm target unavailable::wasm32-wasip2 不可用 → cordis-wasm 新 fixture 那遍（${{ matrix.name }}）按 §9.2 跳过并记录（提交 fixture 那遍照常）"' 'test-fresh 跳过时显式 warning（不静默绿）' 1
  req_check '          if [ "${{ steps.guest-cache.outputs.cache-hit }}" = "true" ]; then' 'guest cache 命中分支' 2
  req_check '            bash scripts/build-guest-fixtures.sh "$RUNNER_TEMP/wasm-fixtures"' 'guest 未命中才真编' 2
  req_check '          path: ~/.cargo/registry' 'cargo registry cache 路径（6 处）' 6
  req_check '          key: cargo-registry-${{ hashFiles('"'"'Cargo.lock'"'"') }}-v1' 'cargo registry cache key（6 处）' 6
  req_check '        run: cargo fetch --locked' 'gates 的 cargo fetch（先填 registry）' 1
  req_check '          key: guest-fixtures-${{ hashFiles('"'"'guest/**'"'"', '"'"'scripts/build-guest-fixtures.sh'"'"', '"'"'rust-toolchain.toml'"'"') }}-v1' 'guest fixture cache key（2 处）' 2
  if [ -z "$req_missing" ]; then
    ok "门禁与关键命令整行恰 1 次（除注明多处的）：fmt / doc / lint-wiki / check-deps / 守卫 / parity-items / p1-parity-items / parity-refs / wasm-parity-items / ac09 / 两个 clippy / guest-sdk / wasm-host（build + run + grep helloworld）/ target add / guest 构建分支 / cargo registry cache 5 处 / guest fixture cache 2 处"
  else
    ng "必跑门禁或关键命令缺失 / 次数不对：$req_missing"
  fi

  # clippy 两个 job 的 -p 列表：并集 == workspace 成员，且不重
  local clip_bad="" c_all="" c_sorted=""
  for p in $CLIPPY_FAST_PKGS; do cfast[$p]=1; done
  for p in $CLIPPY_WASM_PKGS; do cwasm[$p]=1; done
  for p in "${!cfast[@]}"; do
    [ -n "${cwasm[$p]:-}" ] && clip_bad="$clip_bad $p 同时在 fast 与 wasm"
    c_all="$c_all $p"
  done
  for p in "${!cwasm[@]}"; do c_all="$c_all $p"; done
  c_sorted="$(printf '%s\n' $c_all | grep -v '^$' | sort | tr '\n' ' ')"
  local m_sorted
  m_sorted="$(printf '%s\n' "${member_names[@]}" | sort | tr '\n' ' ')"
  if [ -z "$clip_bad" ] && [ "$c_sorted" = "$m_sorted" ]; then
    ok "clippy 拆分覆盖等价：clippy-fast（${#cfast[@]} 个包）+ clippy-wasm（${#cwasm[@]} 个包）并集 == workspace 成员 ${#member_names[@]} 个、互不重叠；两个 job 的 -p 列表与 emit-clippy 逐字一致"
  else
    ng "clippy 拆分不对：冲突[$clip_bad] 并集「$c_sorted」 vs 成员「$m_sorted」"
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
  emit-matrix)
    case "${2:-}" in
      test | fresh) emit_matrix "$2" ;;
      *) echo "emit-matrix 只接受 test|fresh" >&2; exit 2 ;;
    esac
    ;;
  emit-clippy)
    case "${2:-}" in
      fast | wasm) emit_clippy "$2"; echo ;;
      *) echo "emit-clippy 只接受 fast|wasm" >&2; exit 2 ;;
    esac
    ;;
  -h | --help) usage ;;
  *)
    echo "未知子命令：${1:-}" >&2
    usage >&2
    exit 2
    ;;
esac
