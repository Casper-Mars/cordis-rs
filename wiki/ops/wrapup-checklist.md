# 运维页：卡收尾清单

> 每张卡**验收之后 / 交付之前**过一遍。两条都是本轮实际踩到的（不是假想项）：① 容器里的 `/target` 还留着上一张卡的陈旧指纹目录与 `incremental`；② PR 正文里的汇总数字与脚本实际输出差一条（写 `PASS 5`、实际 `PASS 6`）。
> 门禁命令表见 `AGENTS.md` 的命令列表（`bash scripts/lint-wiki.sh` / `check-deps.sh` / `check-parity-items.sh` / `check-p1-parity-items.sh` / `check-wasm-parity-items.sh`；不全，以 `AGENTS.md` 的命令列表为准）；容器口径（`CARGO_TARGET_DIR=/target`、`CARGO_INCREMENTAL=0`）见 `docs/test-baseline.md` §4.19 / §4.20。

## 1 每卡验收后清 `/target` 的陈旧指纹目录与 `incremental`

- **什么时候**：一张卡验收通过之后；同一容器里换 worktree / 切分支 / 接下一张卡时**尤其**要做。
- **清什么**：容器里的 cargo 目标目录（`CARGO_TARGET_DIR`，本项目的容器口径就是 `/target`）下**属于旧树**的 `debug/.fingerprint` / `release/.fingerprint` 陈旧指纹目录，以及 `debug/incremental` / `release/incremental`；guest 独立 workspace 用的 `/target/guest`（`scripts/build-guest-fixtures.sh` 那一份）同理。
- **为什么**：指纹目录与 `incremental` 按旧 worktree / 旧 commit 的源码树算出来，留在卷里会被下一张卡的构建复用 —— 门禁读数是旧树的、或者增量白跑，于是「这次跑出来的 PASS」变成不能自证的东西。
- **怎么清**：容器里 `rm -rf /target/debug/incremental /target/release/incremental`，再删掉 `.fingerprint` 下的陈旧目录（分不清哪条陈旧就把那份 `.fingerprint` 整份删掉，重跑一次构建即可）。只动 `/target`，**不碰仓库里的任何文件**；这一条属于环境清理，不进 `git status`。

## 2 PR 正文与账本数字一致性检查

- **什么时候**：push 之前、开 PR / 改 PR 正文之前。
- **查什么**：PR 正文里出现的**每一个汇总数字** —— 门禁脚本的 `PASS <n> / FAIL <n>`（`bash scripts/lint-wiki.sh`、`bash scripts/check-deps.sh`、`bash scripts/check-parity-items.sh`、`bash scripts/check-p1-parity-items.sh`、`bash scripts/check-wasm-parity-items.sh`）、缺项数、用例条数、`cargo test` 的 `N passed` —— 都要跟**同一次运行**的实际输出逐条对上。
- **为什么**：本轮出现过 PR 正文写 `PASS 5`、脚本实际输出 `PASS 6` 的情况。差一条不只是难看：这些数字是下一张卡与 Tester 复跑的基线，错一个会把「缺项 0」「用例数」这类判据一起写歪。
- **怎么算过**：先跑脚本拿实际输出 → 再写 / 改 PR 正文 → 回头复核一遍；若脚本输出变了（脚本没改、环境或页数变了导致 `PASS` 条数变），同批更新 PR 正文与仓库内账本，别只改一边。
