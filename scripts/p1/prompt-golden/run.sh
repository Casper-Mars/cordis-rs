#!/usr/bin/env bash
# P1-04 黄金对照：离线跑一遍（快照 → 生成样本 + manifest → TS 判官写 verdict）。
#
#   P1_TS_UPSTREAM=/path/to/deepseek-harness bash scripts/p1/prompt-golden/run.sh
#
# 不进 CI；node 脚本用 node 24（type stripping + node:module 的 registerHooks），不装 npm。
# 环境变量：P1_TS_UPSTREAM 给本地上游 git checkout（按 git show <pin>:<path> 取 3 个源文件并校验 sha256）；
# 快照 .p1-ts-snapshot/ 就位后离线复跑不需要它。
set -euo pipefail
cd "$(dirname "$0")" || exit 1

node --import ./hook.mjs ./generate.mjs
node --import ./hook.mjs ./verify.mjs --write-verdict
echo 'prompt-golden ok：样本与 manifest.json 已重写、ts-verdict.json 已重写（接着跑 bash scripts/check-p1-04-fixtures.sh）'
