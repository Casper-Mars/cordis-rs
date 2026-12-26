#!/usr/bin/env bash
# P1-02 三向交换：按 pin 取上游 TS 编解码链到 .p1-ts-snapshot/（唯一要联网 / 摸上游 git 的一步）。
#
#   bash scripts/p1/ts-exchange/fetch-pin.sh
#
# 取什么（上游 deepseek-harness @ e018ed8 的 7 个 workspace 包 + 1 份真实 v4 夹具）：
#   packages/session/session-format{,-v0-to-v1,-v1-to-v2,-v2-to-v3,-v3-to-v4}
#   packages/util/{values,time}
#   packages/experimental/webworker-runtime/tests/fixtures/.../preview-showcase/session.v4.jsonl（样本 S1 的原件）
# 外加 2 个纯 JS npm 包（@js-temporal/polyfill / rrule，util-time 的依赖）装进同一目录。
#
# 离线复跑：snapshot 就位时这一步直接跳过（generate.mjs / verify.mjs 不碰网络）。
# 上游 git 可以给本地 checkout：P1_TS_UPSTREAM=/path/to/deepseek-harness（不做网络 fetch，只按 pin 取 blob）。
set -uo pipefail
cd "$(dirname "$0")" || exit 1

PIN=e018ed8b99eca2bef24dcd5299146e4e9ab002c4
SNAP=.p1-ts-snapshot
PLAIN_FIXTURE=packages/experimental/webworker-runtime/tests/fixtures/vfs-example/home/sessions/--dsh-workspace--/preview-showcase/session.v4.jsonl
PACKAGES=(
  packages/session/session-format
  packages/session/session-format-v0-to-v1
  packages/session/session-format-v1-to-v2
  packages/session/session-format-v2-to-v3
  packages/session/session-format-v3-to-v4
  packages/util/values
  packages/util/time
)

if [ -f "$SNAP/.pin" ] && [ -d "$SNAP/packages/session/session-format-v3-to-v4" ] && [ -d "$SNAP/node_modules/@js-temporal/polyfill" ]; then
  echo "snapshot 就位（$(cat "$SNAP/.pin")）；离线复跑不需要这一步"
  exit 0
fi

UPSTREAM="${P1_TS_UPSTREAM:-}"
if [ -n "$UPSTREAM" ]; then
  if [ ! -d "$UPSTREAM/.git" ] && [ ! -f "$UPSTREAM/HEAD" ]; then
    echo "FAIL P1_TS_UPSTREAM=$UPSTREAM 不是 git 仓库（离线复跑要一个 checkout）"
    exit 1
  fi
else
  UPSTREAM="$SNAP/upstream"
  if [ ! -d "$UPSTREAM/.git" ]; then
    echo "没有本地上游 checkout（P1_TS_UPSTREAM 未设）：clone 到 $UPSTREAM"
    git clone --filter=blob:none --no-checkout https://github.com/deepseek-ai/deepseek-harness.git "$UPSTREAM" || exit 1
  fi
  git -C "$UPSTREAM" fetch --depth 1 origin "$PIN" >/dev/null 2>&1 || true
fi

if ! git -C "$UPSTREAM" cat-file -e "${PIN}^{commit}" 2>/dev/null; then
  echo "FAIL 上游 pin $PIN 不在 $UPSTREAM 里（pin 错或上游不可达）"
  exit 1
fi

rm -rf "$SNAP/packages"
mkdir -p "$SNAP"
if ! git -C "$UPSTREAM" archive "$PIN" "${PACKAGES[@]}" "$PLAIN_FIXTURE" | tar -x -C "$SNAP"; then
  echo "FAIL 按 pin 取包失败（上游目录结构变了？）"
  exit 1
fi

cat > "$SNAP/package.json" <<'JSON'
{
  "name": "p1-ts-exchange-snapshot",
  "private": true,
  "type": "module",
  "dependencies": {
    "@js-temporal/polyfill": "0.5.1",
    "rrule": "2.8.1"
  }
}
JSON
if [ ! -d "$SNAP/node_modules" ]; then
  ( cd "$SNAP" && npm install --no-audit --no-fund --loglevel=error ) || {
    echo "FAIL npm install 失败（离线复跑时 snapshot 应已就位）"
    exit 1
  }
fi

printf 'pin=%s\nplain_fixture=%s\nnpm=@js-temporal/polyfill@0.5.1 rrule@2.8.1\n' "$PIN" "$PLAIN_FIXTURE" > "$SNAP/.pin"
echo "snapshot 就位：$SNAP（pin $PIN）"
