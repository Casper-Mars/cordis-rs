#!/usr/bin/env bash
# M4 / T11 资源实测驱动（方案 §9.5 的九项）：bash scripts/measure-resources.sh
#
# 输出是一串 key=value 行（env.* / item1.* … item9.*），照抄进 docs/tech/m4-resource-measurement.md。
# 本脚本只测、不改仓库（临时产物全落在 <CARGO_TARGET_DIR>/m4_t11_scratch，测完即清；M4_MEASURE_KEEP=1 保留）。
#
# 九项的分工：
#   - 第 1 / 2 / 3 项（冷构建时间 / 依赖数 / 产物增量）由本脚本直接调 cargo / size / nm 测；
#   - 第 4–9 项（组件冷编译 / 实例化激活 / 常驻内存 / 调用延迟 / 空闲开销 / 动态桥延迟）由
#     scripts/resource-measure 这个独立 workspace 里的 m4-resource-measure 程序测（见它 src/main.rs 的头注释）。
#
# 前置：容器里装了 wasm32-wasip2 target（rustup target add wasm32-wasip2）；依赖已 fetch（--locked 离线可跑）。
# 用法（dev 容器里、仓库根）：
#   CARGO_TARGET_DIR=/target bash scripts/measure-resources.sh
# 可选环境变量：M4_MEASURE_COMMIT（commit 的记录值，容器里没有 git 时由调用方给）、M4_MEASURE_KEEP=1（保留 scratch）。
set -euo pipefail
cd "$(dirname "$0")/.."
root="$PWD"

base="${CARGO_TARGET_DIR:-$root/target}"
base="${base%/}"
scratch="$base/m4_t11_scratch"
# 只清自己建的那一个目录（写死后缀，指到别处就拒绝）。
case "$scratch" in
  */m4_t11_scratch) rm -rf -- "$scratch" ;;
  *) echo "refuse to clean unexpected scratch path: $scratch" >&2; exit 1 ;;
esac
mkdir -p "$scratch"

say() { printf '%s\n' "$*"; }
sha_of() { if [ -f "$1" ]; then sha256sum "$1" | awk '{print $1}'; else echo "missing"; fi; }

say "# M4 / T11 资源实测（方案 §9.5 九项；profile=release）"
say "env.date_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
say "env.kernel=$(uname -srm)"
say "env.os=$(awk -F= '/^PRETTY_NAME=/ {gsub(/"/, "", $2); print $2}' /etc/os-release 2>/dev/null || echo unknown)"
say "env.arch=$(uname -m)"
cpu_model=$(awk -F: '/model name/ {gsub(/^ +/, "", $2); print $2; exit}' /proc/cpuinfo)
if [ -z "$cpu_model" ]; then
  cpu_implementer=$(awk -F: '/CPU implementer/ {gsub(/ /, "", $2); print $2; exit}' /proc/cpuinfo)
  cpu_part=$(awk -F: '/CPU part/ {gsub(/ /, "", $2); print $2; exit}' /proc/cpuinfo)
  cpu_model="unavailable (/proc/cpuinfo 无 model name；CPU implementer=$cpu_implementer CPU part=$cpu_part；aarch64 虚拟机)"
fi
say "env.cpu_model=$cpu_model"
say "env.cpu_cores=$(nproc)"
say "env.mem_total_kib=$(awk '/^MemTotal:/ {print $2}' /proc/meminfo)"
say "env.toolchain_channel=$(awk -F'"' '/^channel/ {print $2}' rust-toolchain.toml)"
say "env.rustc=$(rustc --version)"
say "env.cargo=$(cargo --version)"
say "env.wasmtime=$(cargo tree -p cordis-wasm -e normal --depth 1 --prefix none --locked | awk '$1 == "wasmtime" {print $2}')"
say "env.commit=${M4_MEASURE_COMMIT:-unknown}"
say "env.profile=release"
say "env.cargo_target_dir=$base"
say "env.lock_workspace_sha256=$(sha_of Cargo.lock)"
say "env.lock_measure_sha256=$(sha_of scripts/resource-measure/Cargo.lock)"
say "env.lock_measure_guest_sha256=$(sha_of scripts/resource-measure/guest/Cargo.lock)"

# ---- 第 2 项：依赖数增量（cargo tree 行数）-----------------------------------------------
say "# item2：依赖数（cargo tree | wc -l；只记录，不设线）"
item2_wasm=$(cargo tree -p cordis-wasm --locked | wc -l)
item2_runtime=$(cargo tree -p cordis-runtime --locked | wc -l)
say "item2.cordis_wasm_lines=$item2_wasm"
say "item2.cordis_runtime_lines=$item2_runtime"
say "item2.delta=$((item2_wasm - item2_runtime))"

# ---- 第 1 项：宿主冷构建时间增量 ---------------------------------------------------------
# 两次都是干净 target 目录的 release 构建：对照组 = 同一 commit 不带 cordis-wasm 的 workspace，
# 实验组 = 整个 workspace（含 cordis-wasm → wasmtime + cranelift）。增量 = 两次 wall time 之差。
say "# item1：宿主冷构建时间（干净 target 的 release 构建；同一个 commit）"
cold_control="$scratch/cold_control"
cold_with="$scratch/cold_with"
build_wall_ms() {
  local label="$1"; shift
  local log="$scratch/$label.log" start end
  start=$(date +%s%N)
  if ! "$@" >"$log" 2>&1; then
    echo "FAIL $label：cargo 失败，日志尾部：" >&2
    tail -20 "$log" >&2
    exit 1
  fi
  end=$(date +%s%N)
  echo $(( (end - start) / 1000000 ))
}
# 口径（评审 minor）：实验组多带 --timings（写一份 HTML 报告）、对照组不带 —— 这层开销很小
# （量级 <1%，落在 §4 的 ±1–3% 抖动里；题注见 docs/tech/m4-resource-measurement.md §5 第 1 行）。
# 不改它、也不为它多跑一次构建。
item1_control_ms=$(build_wall_ms item1_control env CARGO_TARGET_DIR="$cold_control" cargo build --release --workspace --exclude cordis-wasm --locked)
item1_with_ms=$(build_wall_ms item1_with env CARGO_TARGET_DIR="$cold_with" cargo build --release --workspace --timings --locked)
say "item1.cold_control_wall_ms=$item1_control_ms"
say "item1.cold_with_cordis_wasm_wall_ms=$item1_with_ms"
say "item1.increment_wall_ms=$((item1_with_ms - item1_control_ms))"

# --timings 的 HTML 里 UNIT_DATA 每个 unit 一组 "name" / "duration"（秒）；按名字前缀归类求和。
timing_html="$cold_with/cargo-timings/cargo-timing.html"
if [ -f "$timing_html" ]; then
  unit_rows="$scratch/item1_units.tsv"
  awk '
    /"name": / { name = $0; sub(/.*"name": "/, "", name); sub(/".*/, "", name) }
    /"duration": / { dur = $0; sub(/.*"duration": /, "", dur); sub(/,.*/, "", dur); printf "%s\t%s\n", name, dur }
  ' "$timing_html" > "$unit_rows"
  awk -F '\t' '
    $1 ~ /^(wasmtime|cranelift)/ { total += $2; units += 1 }
    $1 ~ /^wasmtime/ { wasmtime += $2 }
    $1 ~ /^cranelift/ { cranelift += $2 }
    END {
      printf "item1.timings_units=%d\n", units
      printf "item1.timings_wasmtime_cranelift_sum_s=%.2f\n", total
      printf "item1.timings_wasmtime_sum_s=%.2f\n", wasmtime
      printf "item1.timings_cranelift_sum_s=%.2f\n", cranelift
    }
  ' "$unit_rows"
  awk -F '\t' '$1 ~ /^(wasmtime|cranelift)/ { sum[$1] += $2 } END { for (name in sum) printf "%.2f\t%s\n", sum[name], name }' "$unit_rows" \
    | sort -rn | head -10 \
    | awk -F '\t' '{ printf "item1.timings_top_%d=%s:%.2fs\n", NR, $2, $1 }'
else
  say "item1.timings=missing (no $timing_html)"
fi

# ---- 第 3 项：宿主 release 产物增量 ------------------------------------------------------
# 同一个 target（上面刚编完的那份）：两个示例各自的产物字节数 + size + wasm_host 的 top 10 符号。
say "# item3：宿主 release 产物增量（--example wasm_host vs --example hello；同一 target）"
build_example() {
  local label="$1"; shift
  local log="$scratch/$label.log"
  if ! env CARGO_TARGET_DIR="$cold_with" cargo "$@" >"$log" 2>&1; then
    echo "FAIL $label：cargo 失败，日志尾部：" >&2
    tail -20 "$log" >&2
    exit 1
  fi
  rm -f -- "$log"
}
build_example item3_hello build --release -p cordis-runtime --example hello --locked --quiet
build_example item3_wasm_host build --release -p cordis-runtime --features wasm --example wasm_host --locked --quiet
hello_bin="$cold_with/release/examples/hello"
wasm_bin="$cold_with/release/examples/wasm_host"
item3_hello_bytes=$(stat -c %s "$hello_bin")
item3_wasm_bytes=$(stat -c %s "$wasm_bin")
say "item3.hello_example_bytes=$item3_hello_bytes"
say "item3.wasm_host_example_bytes=$item3_wasm_bytes"
say "item3.increment_bytes=$((item3_wasm_bytes - item3_hello_bytes))"
say "item3.hello_example_size_text=$(size "$hello_bin" | awk 'NR==2 {print $1}')"
say "item3.hello_example_size_data=$(size "$hello_bin" | awk 'NR==2 {print $2}')"
say "item3.wasm_host_example_size_text=$(size "$wasm_bin" | awk 'NR==2 {print $1}')"
say "item3.wasm_host_example_size_data=$(size "$wasm_bin" | awk 'NR==2 {print $2}')"
item3_text_bytes=$(size "$wasm_bin" | awk 'NR==2 {print $1}')
# top 10 符号（按大小降序；nm 的符号名是 rustc 的 legacy mangling，未 demangle）。
nm -S --size-sort --radix=d "$wasm_bin" | tail -10 | tac \
  | awk -v total="$item3_text_bytes" '{ printf "item3.top_symbol_%d=%s bytes pct=%.2f%% name=%s\n", NR, $2, ($2 * 100 / total), $4 }'
say "item3.top_symbol_denominator_text_bytes=$item3_text_bytes"

# ---- 第 4–9 项：测量程序（独立 workspace，host 侧 release 编译）---------------------------
say "# item4–9：测量程序（scripts/resource-measure；先按 wasm32-wasip2 编实测用的 guest 夹具）"
if ! env CARGO_TARGET_DIR="$scratch/guest" cargo build --release --target wasm32-wasip2 \
    --manifest-path scripts/resource-measure/guest/Cargo.toml --locked --quiet >"$scratch/guest_build.log" 2>&1; then
  echo "FAIL guest build（前提：rustup target add wasm32-wasip2）：" >&2
  tail -20 "$scratch/guest_build.log" >&2
  exit 1
fi
fixtures="$scratch/fixtures"
mkdir -p "$fixtures/measure-provider" "$fixtures/measure-consumer"
cp "$scratch/guest/wasm32-wasip2/release/measure_provider.wasm" "$fixtures/measure-provider/"
cp scripts/resource-measure/guest/measure_provider/manifest.yaml "$fixtures/measure-provider/"
cp "$scratch/guest/wasm32-wasip2/release/measure_consumer.wasm" "$fixtures/measure-consumer/"
cp scripts/resource-measure/guest/measure_consumer/manifest.yaml "$fixtures/measure-consumer/"
say "item9.provider_bytes=$(stat -c %s "$fixtures/measure-provider/measure_provider.wasm")"
say "item9.consumer_bytes=$(stat -c %s "$fixtures/measure-consumer/measure_consumer.wasm")"

if ! env CARGO_TARGET_DIR="$scratch/measure" cargo build --release \
    --manifest-path scripts/resource-measure/Cargo.toml --locked --quiet >"$scratch/measure_build.log" 2>&1; then
  echo "FAIL measure build：" >&2
  tail -20 "$scratch/measure_build.log" >&2
  exit 1
fi
measure_bin="$scratch/measure/release/m4-resource-measure"
hello_wasm="$root/crates/cordis-wasm/tests/fixtures/hello/hello.wasm"
hello_manifest="$root/crates/cordis-wasm/tests/fixtures/hello/manifest.yaml"

"$measure_bin" component-compile --hello-wasm "$hello_wasm"
"$measure_bin" activate --hello-wasm "$hello_wasm" --hello-manifest "$hello_manifest"
"$measure_bin" memory --hello-wasm "$hello_wasm" --hello-manifest "$hello_manifest"
"$measure_bin" call-latency --fixtures "$fixtures"
"$measure_bin" idle --hello-wasm "$hello_wasm" --hello-manifest "$hello_manifest"
"$measure_bin" dynamic-bridge --fixtures "$fixtures"

# ---- 收尾：清掉自己建的 scratch（测完即清，不撑爆 target 目录）-----------------------------
if [ "${M4_MEASURE_KEEP:-0}" = "1" ]; then
  say "scratch.kept=$scratch"
else
  rm -rf -- "$scratch"
  say "scratch.cleaned=true"
fi
say "# done"
