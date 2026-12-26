#!/usr/bin/env bash
# P1-02 三向交换：离线跑一遍（取快照 → 生成样本 → TS 判官写 verdict）。
#
#   bash scripts/p1/ts-exchange/run.sh
#
# 不进 CI；节点脚本用 node 24（--experimental-transform-types + node:module 的 registerHooks）。
# 环境变量：P1_TS_UPSTREAM 给本地上游 git checkout（离线取 pin 用；不给才去 clone）。
set -euo pipefail
cd "$(dirname "$0")" || exit 1

bash ./fetch-pin.sh
node --experimental-transform-types --import ./hook.mjs ./generate.mjs
node --experimental-transform-types --import ./hook.mjs ./verify.mjs --write-verdict
echo 'ts-exchange ok：样本已生成、ts-verdict.json 已重写（记得把 sha 同步进 manifest.json 并跑 check-p1-02-fixtures.sh）'
