#!/usr/bin/env bash
# 依赖边界门：bash scripts/check-deps.sh
#
# 取数比对一律用 here-string（`grep -qx … <<< "$var"`），不用 `printf … | grep -q`：脚本头是
# set -uo pipefail，grep 命中提前退出会把 printf 打成 SIGPIPE、把「名字存在」误判成不存在
# （P1-02 / T8 顺手收的同型管道，语义 / 输出不变）。
#
# 覆盖设计里的依赖边界断言（**脚本实际 PASS 26 条**，逐条见下面 1–20 与每次运行的 PASS 行；
# 第 15 条内部是 (a) / (b) / (c) 三条子断言、合成一行 PASS —— T2 的 `check_tree rscordis` 那条占的
# 仍是第 15 条这一个 PASS；P1-01 / T1 补的两条是第 16、17 条）：
# §5.2 / §9.1 的三条 tree（core / core-macros / loader）+ M3 的插件包与薄壳 tree 断言八条（logger-console /
# timer 只到 core；group / include 薄壳只到 loader 各两条；hmr 只到 core / loader / timer / serde_json
# 两条）+ §9.1 的代码面 grep 一条（std::fs / std::process / std::net）+ §9.1 的 notify 反向断言一条
# （T7 / API-32：cargo tree -i notify 只列出 cordis-runtime；T3 起宿主 rscordis 也在反向树里 —— 它依赖
# cordis-runtime，整 workspace 视角的 feature 统一会把 std-watch 打开）+ M4 §9.1 的 wasmtime 两条（反向
# 只到 cordis-wasm、开了 wasm feature 的 cordis-runtime 与宿主 rscordis；core / loader 的正常依赖树里
# grep 不到）+ M5 §9.1 / §9.2 的 store 与 rscordis 四条（第 11–14 条）+ rscordis 依赖面三条（第 15 条）
# + ureq 反向断言一条（T8 引入索引抓取后加，§9.2 第 4 条：ureq 只到 rscordis；P1-03 / T3 起再加
# dsh-transport-ureq）+ 传输 crate 依赖面一条（第 20 条，P1-03 / T3 加）：
#
#   1. §5.2 / §9.1 的 tree 断言之一：cargo tree -p cordis-core -e normal 无 tokio / 异步运行时 /
#      HTTP / fs crate；
#   2. §5.2 的 tree 断言之二：cargo tree -p cordis-core-macros -e normal 只允许编译期依赖
#      （syn / quote / proc-macro2 / unicode-ident），不依赖任何运行时 crate（尤其不依赖 core）；
#   3. §5.2 / §9.1 的 tree 断言之三：cargo tree -p cordis-loader -e normal 无 tokio / 异步运行时 /
#      HTTP / fs crate；
#   4. §9.1 的插件包 tree 断言（M3 起逐包加，每卡自带一条）：cargo tree -p cordis-plugin-timer -e normal
#      与 cargo tree -p cordis-plugin-logger-console -e normal 都无 tokio / 异步运行时 / HTTP / fs crate
#      （timer：时间只从注入的 TimerDriver 来，不变式 6 的 Clock 条款；断言不验允许名单）；
#   5. §9.1 的薄壳插件包 tree 断言（M3 工作项 1 的两个包，每包一条）：cordis-plugin-group /
#      cordis-plugin-include 的正常依赖只到装载层 —— 正常依赖树无 tokio / 异步运行时 / HTTP / fs
#      crate，直接依赖只有 cordis-loader（不越级依赖 core / runtime），且 cordis-loader 不得反向
#      依赖这个包（插件包 → loader 是单向边，反向会成环）；
#   6. §9.1 的代码面断言：std::fs / std::process / std::net 只命中 crates/cordis-runtime/，外加
#      M5 §9.2 第 2 条的白名单 —— crates/cordis-plugin-store/ 只放行 std::fs（process / net 仍只在
#      crates/cordis-runtime/）；crates/rscordis/ 三者都允许（工具适配器要 std::process、自己的落盘
#      要 std::fs，std::net 是留给后续卡的默认拒绝面）；P1-02 §10.2 ① / D-P1-02-02 的白名单 ——
#      crates/dsh-core/src/session_persistence_jsonl/ 只放行 std::fs（JSONL 后端的 std store 要碰文件
#      系统；process / net 仍不许进）；crates/dsh-core/tests/ 放行 std::fs + std::process（真实跨进程
#      用例要起子进程：P1-02 / T4，2026-12-26 用户签的 A 口径；std::net 仍禁）；P1-03 / T3 的白名单 ——
#      crates/dsh-transport-ureq/tests/ 放行 std::net（真 ureq 打本机回环服务；**只有 tests/ 放行，src/ 仍禁**，
#      这里的 std::fs / std::process 也仍禁）；P1-07 §8 I8 的白名单 —— crates/dsh-core/src/sandbox/ 只放行
#      std::fs（roots 的 canonical / stat 与诊断的 workdir 探测要碰文件系统；**process / net 仍不许进**，
#      I8 明写「sandbox_local 不 use std::process」）；P1-07 / T2 的白名单 —— crates/dsh-core/src/fs_local/
#      只放行 std::fs（本地后端：目标 realpath、读 / 写 / 删 / 移、原子发布都要碰盘；**process / net 仍禁**，
#      I8）；P1-07 / T5 的白名单 —— crates/dsh-core/src/fs_sandbox/ 只放行 std::fs（围栏的包含判定要
#      stat 根与祖先并比 (dev, ino) 身份；**process / net 仍禁**，I8）。八处之外的任何命中，以及 store 里
#      的 process / net、dsh-core 用例里的 net、transport-ureq 的
#      src/ 里的 fs / process / net、sandbox / fs_local 里的 process / net，都判 FAIL。
#   7. §9.1 / §5.2 的 hmr 插件包 tree 断言（工作项 4，M3 的最后一条正向断言）：cordis-plugin-hmr 的正常
#      依赖只到 cordis-core / cordis-loader / cordis-plugin-timer / serde_json 这个范围 —— 深度 1 的直接
#      依赖确实且只有这四个，整棵正常依赖树里没有别的 cordis-* 成员（不含 runtime / 其它插件），无
#      tokio / 异步运行时 / HTTP / fs crate（notify 也不许），且三个被依赖的成员都不反向依赖 hmr
#      （hmr 不碰文件系统：监听走注入的 WatchDriver，读配置走 Loader 已注入的 FileStore）。
#   8. §9.1 的 notify 反向断言（M3 的 T7 / API-32：默认监听驱动 StdWatchDriver 只在 cordis-runtime）：
#      `cargo tree -i notify -e normal,dev` 只列出 cordis-runtime（T3 起再加宿主 rscordis —— 它依赖
#      cordis-runtime，而整 workspace 视角的 feature 统一会让 cordis-runtime 的默认 feature std-watch
#      打开，反向树必然把 rscordis 列出来；**notify 的直接依赖方仍然只有 cordis-runtime**，rscordis 自己
#      的 `cargo tree -p rscordis -e normal` 里没有 notify，由第 15 条 (c) 兜住）—— 其余成员的**正常
#      与开发**依赖树里都不得出现 notify（正向侧由上面的 FORBIDDEN 名单兜「正常依赖树」，这里补「反向只有
#      这两处」并把 `[dev-dependencies]` 也一起看：某个成员把 notify 放进测试依赖同样红）；notify 被删空
#      （反向树里连 cordis-runtime 都没有）同样判失败，不许把断言悄悄变空。
#   9. M4 §9.1 的 wasmtime 反向断言：`cargo tree -i wasmtime -e normal,dev` 只许列出 cordis-wasm、
#      开了 wasm feature 的 cordis-runtime，以及宿主 rscordis（M5 §9.2 第 4 条：rscordis 是 wasmtime 与
#      reqwest / ureq 的唯一新入口；T3 宿主接线起 rscordis 引 cordis-wasm 与 cordis-runtime）。**比方案
#      §9.1 原文更严**：方案只写「正常依赖树」，这里与 notify 那条（第 8 条）同口径把
#      `[dev-dependencies]` 也一起看（`-e normal,dev`）—— 否则 wasmtime 进树后别的成员把它放进开发
#      依赖就测不出来。「出现在不该出现的 crate 里」（反向树里列出这三处之外的包）判红；
#      「cargo tree 因别的错失败」「反向树成功却没有任何 cordis-* 依赖方（断言变空）」也判红 ——
#      「不在树里」（did not match any packages，M4 引入前的那一档）与「在不该在的 crate 里」分开判，
#      不把不存在判成红，也不让断言悄悄变空；
#  10. M4 §9.1 的 wasmtime 正向缺失断言：cordis-core / cordis-loader 的依赖树里 grep 不到 wasmtime。
#      **同第 9 条，比方案 §9.1 原文更严**：连开发依赖一起看（`-e normal,dev`，不是只 `-e normal`）。
#      两棵树都真的拉到（tree_names 失败即红、树为空也判红）才看有没有它 —— 此刻树里没有 wasmtime
#      所以是绿的，等 cordis-wasm 引入 wasmtime 后这条开始真的咬；与第 9 条配套：反向往「只在
#      cordis-wasm」、正向往「core / loader 必无（含开发依赖）」。
#
#  11. M5 §9.2 第 1 条（store 版；T2 再补 rscordis）：cordis-core / cordis-loader / cordis-runtime /
#      cordis-wasm / 5 个插件包的依赖树（含开发依赖 -e normal,dev）里**没有** cordis-plugin-store
#      （新数据层只在最上层；T2 加 rscordis 时把 rscordis 也加进这条的禁止名单）。
#  12. M5 §9.2 第 2 条之外的同口径 tree 断言：cordis-plugin-store 的正常依赖树无 tokio / 异步运行时 /
#      HTTP / fs crate（与既有 check_tree 同一份 FORBIDDEN）。
#  13. M5 §9.2 第 3 条：cordis-plugin-store 的依赖树（含开发依赖 -e normal,dev）里**没有** tokio /
#      wasmtime / ureq / clap（数据层不背运行时、网络与命令面；也不许经开发依赖绕进来）。
#  14. M5 §9.2 第 1 条（rscordis 版，T2 加）：cordis-core / cordis-loader / cordis-runtime /
#      cordis-wasm / 5 个插件包 / cordis-plugin-store 的依赖树（含开发依赖 -e normal,dev）里**没有**
#      rscordis（CLI 只在最上层；下层与数据层都不得反向依赖它）。
#  15. M5 §9.1 / §9.2 第 4 条的 rscordis 依赖面（**T3 改准**；一条 PASS，内含 (a) / (b) / (c) 三条子断言）：T3 起 rscordis 是宿主
#      （§5.5 的启动十步），运行时**要** tokio（signal / current_thread 执行器）与 wasmtime（经
#      cordis-runtime 的 wasm feature 与 cordis-wasm）—— §9.2 第 4 条明写「rscordis 是 wasmtime 与
#      reqwest / ureq 唯一的新入口」、§9.1 允许 rscordis 引 tokio（signal）。所以 T2 那条
#      「rscordis 的正常依赖树无 tokio / 异步运行时 / HTTP / fs crate」（同一份 FORBIDDEN）在 T3
#      之后不再成立（tokio / mio / rustix 都是预期依赖），换成三条仍能咬的断言：
#        (a) rscordis 的正常依赖树里 **cordis-* 成员**只允许宿主必需的那七个 —— cordis-core /
#            cordis-core-macros / cordis-loader / cordis-runtime / cordis-wasm / cordis-plugin-store /
#            cordis-plugin-timer（不顺手把别的插件包拉进来；也不许反向依赖 rscordis 自己）；
#        (b) 网络客户端**只放行 ureq**（T8 索引抓取按 §9.2 第 4 条引入；**只允许 ureq**，reqwest /
#            hyper 仍禁）：正常依赖树里没有 reqwest / hyper；ureq 的**反向**断言另立一条
#            （check_ureq_reverse：cargo tree -i ureq 只列出 rscordis 与 dsh-transport-ureq；P1-03 / T3 起
#            传输 crate 也是 ureq 的依赖方，见 ADR v1.1 G1）；
#            T7 的注册来源走外部 `wkg` 工具、没有引任何 HTTP crate；
#        (c) 没开 std-watch：正常依赖树里**没有** notify / cordis-plugin-hmr（宿主接线不需要文件监听；
#            rscordis 给 cordis-runtime 关掉了默认 feature、只开 std-fs + wasm，别悄悄靠默认 feature
#            把监听带进来）。
#      代码面（std::fs / std::process / std::net）的白名单是第 6 条那条 grep；CLI 自己的 clap /
#      serde_json / semver 仍不在任何禁用名单里。
#  16. P1-01 方案 §4.4 第 3 条 + §9.3：产品层 crate `dsh-core` 的**正向依赖面** —— 正常依赖树只允许
#      cordis-core（+ 它的传递 proc-macro 与 futures-util）、serde / serde_json 这一圈（深度 1 的直接
#      依赖确实且只有 cordis-core / serde / serde_json / zstd），没有 cordis-loader / cordis-runtime /
#      cordis-wasm / 五个插件包 / cordis-plugin-store / rscordis，也没有 tokio / 异步运行时 / HTTP /
#      fs crate（同一份 FORBIDDEN 名单）；树里缺 cordis-core / serde / serde_json 任一（依赖被删空）
#      同样判红。P1-01 方案 §9.3 明写本单元把这条补进门禁（21 → 23 的第二条）。
#  18. P1-02 方案 §10.2 ② + §5.7（T3 加，**PASS 23 → 24 的那一条**）：`dsh-core` 的**压缩依赖面** ——
#      正向只加 `zstd` 一个（正常依赖树里必须有 zstd + 它的传递 zstd-safe / zstd-sys），反向仍禁
#      tokio / 异步运行时 / wasmtime / notify / HTTP / 别的 fs crate（同一份 FORBIDDEN + wasmtime）。
#      第 16 条那条只把允许面放宽到 zstd 一圈（它不要求 zstd 在树里），这一条才是「zstd 档要的那一个
#      依赖面」自己的断言：删掉 zstd 或把它换成别的 crate 都会被这一条点名。
#  17. P1-01 方案 §4.4 第 2 条 + §9.3：**内核不反向依赖产品层** —— cordis-core / cordis-loader /
#      cordis-runtime / cordis-wasm 的依赖树（含开发依赖 `-e normal,dev`）里**没有** `dsh-core`
#      （产品层只向上依赖内核；§4.4 第 2 条点名 core / loader，§9.3 的「内核三 crate」在这里取更大面，
#      把 wasm 也一起看，同 §9.3 的口径不放松）。
#  19. P1-03 / T1 拆解计划 §5 集成点 6（**PASS 24 → 25 的那一条**）：样例 provider crate `dsh-provider-echo` 的**依赖面** —— 正向：直接依赖确实且只有 dsh-core / cordis-core / serde_json，正常依赖树只到 dsh-core / cordis-core（+ serde_json 与 zstd 一圈的传递闭包），无 tokio / 异步运行时 / wasmtime / HTTP / fs crate（同一份 FORBIDDEN）；反向：内核四 crate 与 dsh-core 的依赖树（含开发依赖 `-e normal,dev`）里都没有 `dsh-provider-echo`（样例夹具不进产品面 / 内核）。
#  20. P1-03 / T3 拆解计划 §5 集成点 6 + ADR v1.1 的 G4（**PASS 25 → 26 的那一条**）：传输 crate `dsh-transport-ureq` 的**依赖面** —— 正向：直接依赖确实且只有 dsh-core / ureq，正常依赖树只允许 dsh-core 与 ureq 的传递闭包（allowed 白名单按实跑 `cargo tree -p dsh-transport-ureq -e normal`（2026-12-27）落），没有 cordis-loader / cordis-runtime / cordis-wasm / 别的 HTTP 客户端 / 异步运行时 / fs crate（FORBIDDEN 去掉 ureq 的同一份名单）；反向：内核四 crate 与 dsh-core 的依赖树（含开发依赖 `-e normal,dev`）里都没有 `dsh-transport-ureq`（传输实现不进产品面 / 内核）。
#
#  **P1-03 / T3 这次改动（ADR v1.1 / D22 的 G1 / G2 / G4，PASS 25 → 26）**：① `check_ureq_reverse` 的
#  允许名单从「只到 rscordis」改成「rscordis 与 dsh-transport-ureq」（反向树里两处都要在，缺一处判红）；
#  ② 第 6 条代码面 grep 给 `crates/dsh-transport-ureq/tests/` 放行 `std::net`（真 ureq 打本机回环服务；**只有
#  tests/ 放行，src/ 仍禁**，dsh-core 的 tests/ 仍不许 `std::net`，transport-ureq/tests/ 里的 std::fs /
#  std::process 也仍禁）；③ 新增第 20 条 `check_transport_ureq_surface`（传输 crate 的依赖面：正向只到
#  dsh-core + ureq 的闭包、反向内核四 crate 与 dsh-core 都不依赖它）。第 16 / 18 条（dsh-core 的正向与压缩
#  依赖面）、其余条目与 `FORBIDDEN` 常量一条未动。
#
#  **留给后续卡的**（M5 §9.2 第 4 条的 reqwest 那半）：T3 已把 rscordis 加进第 9 条 wasmtime
#  反向断言的允许名单、并把第 15 条按宿主依赖面改准（宿主接线归 T3）；T7 的注册来源走外部 `wkg`
#  工具、没引 HTTP crate；**T8 索引抓取按 §9.2 第 4 条引入 ureq（rustls），只放进 rscordis** ——
#  第 15 条 (b) 的允许面由「没有 ureq / reqwest / hyper」改成「只允许 ureq，reqwest / hyper 仍禁」，
#  并补一条 ureq 反向断言（ureq 只到 rscordis）。reqwest / hyper 仍由第 15 条 (b) 拦着。
#
#  **T8 这次改动（第三次）为什么同样要动门禁**：第 15 条 (b) 的注释本来就写明「到 T7 注册来源 /
#  T8 索引抓取引入时再按第 9 / 15 条同一口径放行」，T8 的索引抓取按方案 §9.1 / §9.2 第 4 条引
#  `ureq`（rustls，只进 rscordis）；不改 (b) 的允许面这一条会误报红。改动面只有 (b) 的 ureq 一项 +
#  新增的 ureq 反向断言（其余断言与 FORBIDDEN 名单一条未动）；与拆解计划 §4 第 6 条「门禁只改两次」
#  的第三次突破同 T3 先例登记在任务 PR 正文，留给 CTO 复核。
#
#  **T3 这次改动为什么突破「拆解计划 §4 第 6 条：门禁只改两次」**：方案 §9.2 第 4 条与 §9.1 明写
#  rscordis 是 wasmtime / 网络的新入口、允许引 tokio（signal）；T3 的宿主接线把宿主依赖（runtime /
#  wasm / tokio signal）引进 rscordis 之后，第 8 / 9 / 15 条按 T2 的 rscordis 形态写死的名单会误报
#  红的（notify / wasmtime 反向树多出 rscordis、第 15 条把 tokio / mio / rustix 当禁止项）。以方案为准、
#  在 T3 改准这三处（其余断言一条未动）；与 §4 第 6 条的冲突登记在任务 PR 正文，留给 CTO 复核。
#
# **P1-02 / T3 这次改动（方案 §10.2 ② 的压缩依赖面）**：`dsh-core` 的正向依赖面加 `zstd` 一个（连同它的传递
# `zstd-safe` / `zstd-sys`）—— 第 16 条的允许面放宽到 zstd 一圈（改口径，不增条数），并新增第 18 条
# 断言这个压缩依赖面（**PASS 23 → 24，本卡只加这 1 条**）；其余禁项（tokio / 异步运行时 / wasmtime /
# notify / HTTP / 别的 fs crate）与 fs 白名单口径一条未动。
#
# **P1-02 / T4 这次改动（fs 白名单的 A 口径，2026-12-26 用户签）**：`crates/dsh-core/tests/` 从「只放行
# std::fs」放宽到「放行 std::fs + std::process」—— 写租约 / pending 两条判据要**真起第二个进程**（`std::process`
# 只在用例里，`crates/dsh-core/src/session_persistence_jsonl/` 仍只放行 std::fs），`std::net` 在 dsh-core 里
# 仍全禁。**只改第 6 条那条 grep 的 dsh-core tests/ 口径与对应注释 / ok 文案，PASS 条数不变（仍 24 条）**；
# 其它断言一条未动。
#
# **P1-02 / T1 这次改动（方案 §10.2 ① 的 fs 白名单）**：只放行
# crates/dsh-core/src/session_persistence_jsonl/ 与 crates/dsh-core/tests/ 的 std::fs（JSONL 后端的
# 文件访问走注入接缝 JsonlFileStore，StdJsonlFileStore 是唯一 std::fs 实现），std::process / std::net
# 仍不许进 dsh-core。**只改第 6 条那条 grep 的口径与注释，PASS 条数不变（仍 23 条）**；其余断言一条未动。
#
# 第 6 条（代码面 grep）的匹配与已知盲区：
#   - 匹配 std::fs / std::process / std::net 的任意出现，以及同一行内的花括号写法
#     `use std::{..., fs/process/net, ...}`（benign 的花括号导入如 `use std::{fmt, path::Path}` 不报）。
#   - 盖不住：花括号写法跨行（`use std::{` 与 `fs,` 分行）、经由别名 / 宏 / 生成代码的路径、
#     以及「用 HTTP 库做语义调用」本身 —— 跨行花括号是写法约束，评审按同一口径看；HTTP 依赖由
#     第 1、3、4、5 条 tree 断言兜（reqwest / hyper 不在允许名单；ureq 只允许出现在 rscordis，
#     由第 15 条 (b) 与 ureq 反向断言兜）。
#
# **stderr 与判定分离（PR #111 收尾）**：所有 cargo tree 调用统一走下面的 tree_run ——
# stdout（依赖树）才进依赖名判定，stderr 单独落到临时文件（成功时只作为 INFO 诊断打印、不参与判定；
# 失败时 tail -5 打印原因并判红），不用 `2>/dev/null` 静默吞。冷 registry 的 Updating / Downloading
# 进度行、并发 cargo 的 `Blocking waiting for file lock` 不再被当成依赖名误红；cargo tree 非零退出 /
# 取不到树 / 断言不满足仍然 exit 非 0 并说清原因。PASS 条数不变（23 条）。
#
# 需要 cargo（依赖树由 Cargo.lock 决定）；任一不过即非零退出。
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1

pass=0
fail=0
ok() { printf 'PASS %s\n' "$1"; pass=$((pass + 1)); }
ng() { printf 'FAIL %s\n' "$1"; fail=$((fail + 1)); }

# 不许出现在正常依赖树里的 crate 名（cargo tree --prefix none 每行第一个词）。
# 异步运行时 / HTTP：内核与 loader 都不跑在它们之上；fs 类 crate：文件读写走注入接口（不变式 6）。
FORBIDDEN='tokio|async-std|async-io|smol|mio|futures-io|reqwest|hyper|ureq|notify|walkdir|tempfile|fs-err|cap-std|rustix|nix'

# cargo tree 的统一出口：**stdout（依赖树）与 stderr 分开**。
#   - stdout 存进 TREE_OUT，只有它参与「依赖名」判定；
#   - stderr 单独落到临时文件（TREE_ERR），成功时只作为 INFO 诊断打到 stderr、不参与判定；
#   - **不吞 stderr**（不用 2>/dev/null）：失败时调用方 tail -5 打印 TREE_ERR 并判红。
# 返回 cargo tree 的退出码（非零 = 真实失败，调用方必须判红，不许静默跳过）。
TREE_ERR_DIR="$(mktemp -d)" || TREE_ERR_DIR=""
if [ -z "$TREE_ERR_DIR" ] || [ ! -d "$TREE_ERR_DIR" ]; then
  ng "mktemp 失败（TMPDIR 不可用）：cargo tree 的 stderr 没有临时文件可落（不静默降级）"
  echo
  echo "# 结果：PASS $pass / FAIL $fail"
  echo "check-deps 失败：$fail 项"
  exit 1
fi
trap 'rm -rf "$TREE_ERR_DIR"' EXIT
TREE_OUT=""
TREE_ERR=""
tree_run() {
  local err rc
  err="$TREE_ERR_DIR/tree.err"
  TREE_OUT="$(cargo tree "$@" 2>"$err")"
  rc=$?
  TREE_ERR="$err"
  if [ "$rc" -ne 0 ]; then
    return "$rc"
  fi
  if [ -s "$err" ]; then
    local total
    total=$(wc -l < "$err" | tr -d ' ')
    printf 'INFO cargo tree %s：stderr（不参与依赖判定，仅诊断；共 %s 行）\n' "$*" "$total" >&2
    if [ "${CORDIS_DEPS_SHOW_STDERR:-0}" = 1 ]; then
      cat "$err" >&2
    else
      head -20 "$err" >&2
      if [ "$total" -gt 20 ]; then
        printf 'INFO …（只显示前 20 行；要看全量设 CORDIS_DEPS_SHOW_STDERR=1）\n' >&2
      fi
    fi
  fi
  return 0
}

# 拉一棵正常依赖树，输出「每行第一个词」（crate 名）；失败时返回非零并打 stderr 尾部。
tree_names() {
  local crate="$1"
  if ! tree_run -p "$crate" -e normal --prefix none --locked; then
    tail -5 "$TREE_ERR" >&2
    return 1
  fi
  printf '%s\n' "$TREE_OUT" | awk '{print $1}'
}

# 拉一棵含开发依赖的依赖树（-e normal,dev），输出「每行第一个词」（crate 名）；失败时返回非零并打尾部。
# 只给 wasmtime 的正向缺失断言用（M4 §9.1 比原文更严的一处：连 [dev-dependencies] 一起看，与 notify 同口径）。
tree_names_with_dev() {
  local crate="$1"
  if ! tree_run -p "$crate" -e normal,dev --prefix none --locked; then
    tail -5 "$TREE_ERR" >&2
    return 1
  fi
  printf '%s\n' "$TREE_OUT" | awk '{print $1}'
}

check_tree() {
  local crate="$1"
  local names
  if ! names=$(tree_names "$crate"); then
    ng "$crate：cargo tree 失败"
    return
  fi
  local hits
  hits=$(printf '%s\n' "$names" | grep -Ex "$FORBIDDEN" | sort -u || true)
  if [ -n "$hits" ]; then
    ng "$crate 的正常依赖里出现禁止的 crate：$(printf '%s' "$hits" | tr '\n' ' ')"
  else
    ok "$crate：正常依赖无 tokio / 异步运行时 / HTTP / fs crate"
  fi
}

# cordis-core-macros 是编译期 crate：只允许 syn / quote / proc-macro2 / unicode-ident（+ 自己）。
check_macros_tree() {
  local names
  if ! names=$(tree_names cordis-core-macros); then
    ng "cordis-core-macros：cargo tree 失败"
    return
  fi
  local allowed='syn|quote|proc-macro2|unicode-ident'
  local unexpected
  unexpected=$(printf '%s\n' "$names" | grep -vx 'cordis-core-macros' | grep -Evx "$allowed" | sort -u || true)
  if [ -n "$unexpected" ]; then
    ng "cordis-core-macros 的正常依赖里出现 allow-list 之外的 crate：$(printf '%s' "$unexpected" | tr '\n' ' ')"
  else
    ok "cordis-core-macros：正常依赖只有 syn / quote / proc-macro2 / unicode-ident（不依赖任何运行时 crate）"
  fi
}

# 薄壳插件包（group / include）：正常依赖只到装载层（依赖方向 插件包 → loader → core）。
# 禁止 crate 的检查先调既有的 check_tree（同一份逻辑，不重抄 FORBIDDEN / 失败文案）；
# 壳层只补两条：「深度 1 的直接依赖确实且只有 cordis-loader」与「cordis-loader 不反向依赖这个包」。
check_shell_tree() {
  local crate="$1"
  local before=$fail
  check_tree "$crate"
  if [ "$fail" -ne "$before" ]; then
    return
  fi
  local depth1 direct
  if ! tree_run -p "$crate" -e normal --prefix none --depth 1 --locked; then
    tail -5 "$TREE_ERR" >&2
    ng "$crate：cargo tree --depth 1 失败"
    return
  fi
  depth1="$TREE_OUT"
  direct=$(printf '%s\n' "$depth1" | awk '{print $1}')
  if ! grep -qx 'cordis-loader' <<< "$direct"; then
    ng "$crate 的正常依赖里没有 cordis-loader（薄壳必须真的只到装载层，依赖被删空不算过）"
    return
  fi
  local unexpected
  unexpected=$(printf '%s\n' "$direct" | grep -vx "$crate" | grep -vx 'cordis-loader' | sort -u || true)
  if [ -n "$unexpected" ]; then
    ng "$crate 的正常依赖里出现 cordis-loader 之外的直接依赖：$(printf '%s' "$unexpected" | tr '\n' ' ')"
    return
  fi
  local loader_names
  if ! loader_names=$(tree_names cordis-loader); then
    ng "$crate：cargo tree -p cordis-loader 失败"
    return
  fi
  if grep -qx "$crate" <<< "$loader_names"; then
    ng "cordis-loader 反向依赖了 $crate（插件包 → loader 是单向边，反向会成环）"
    return
  fi
  ok "$crate：直接依赖确实且只有 cordis-loader，cordis-loader 未反向依赖这个包"
}

# hmr 插件包（工作项 4）：正常依赖只到 core / loader / timer / serde_json 这个范围。
# 写法与 check_shell_tree 一致：printf '%s\n' 的单引号里写反斜杠 n（不是真换行）。
check_hmr_tree() {
  local before=$fail
  check_tree cordis-plugin-hmr
  if [ "$fail" -ne "$before" ]; then
    return
  fi
  local depth1 direct
  if ! tree_run -p cordis-plugin-hmr -e normal --prefix none --depth 1 --locked; then
    tail -5 "$TREE_ERR" >&2
    ng "cordis-plugin-hmr：cargo tree --depth 1 失败"
    return
  fi
  depth1="$TREE_OUT"
  direct=$(printf '%s\n' "$depth1" | awk '{print $1}')
  local allowed_direct='cordis-core|cordis-loader|cordis-plugin-timer|serde_json'
  local unexpected
  unexpected=$(printf '%s\n' "$direct" | grep -vx 'cordis-plugin-hmr' | grep -Evx "$allowed_direct" | sort -u || true)
  if [ -n "$unexpected" ]; then
    ng "cordis-plugin-hmr 的直接依赖超出 cordis-core / cordis-loader / cordis-plugin-timer / serde_json：$(printf '%s' "$unexpected" | tr '\n' ' ')"
    return
  fi
  for needed in cordis-core cordis-loader cordis-plugin-timer serde_json; do
    if ! grep -qx "$needed" <<< "$direct"; then
      ng "cordis-plugin-hmr 的直接依赖里缺 $needed（依赖被删空不算过）"
      return
    fi
  done
  local names
  if ! names=$(tree_names cordis-plugin-hmr); then
    ng "cordis-plugin-hmr：cargo tree 失败"
    return
  fi
  local allowed_cordis='cordis-plugin-hmr|cordis-core|cordis-core-macros|cordis-loader|cordis-plugin-timer'
  local stray
  stray=$(printf '%s\n' "$names" | grep -E '^cordis-' | grep -Evx "$allowed_cordis" | sort -u || true)
  if [ -n "$stray" ]; then
    ng "cordis-plugin-hmr 的正常依赖里出现范围外的 cordis-* 成员：$(printf '%s' "$stray" | tr '\n' ' ')"
    return
  fi
  local dep
  for dep in cordis-core cordis-loader cordis-plugin-timer; do
    local dep_names
    if ! dep_names=$(tree_names "$dep"); then
      ng "cordis-plugin-hmr：cargo tree -p $dep 失败"
      return
    fi
    if grep -qx 'cordis-plugin-hmr' <<< "$dep_names"; then
      ng "$dep 反向依赖了 cordis-plugin-hmr（插件包 → 下层是单向边，反向会成环）"
      return
    fi
  done
  ok "cordis-plugin-hmr：正常依赖只到 cordis-core / cordis-loader / cordis-plugin-timer / serde_json，且下层未反向依赖它"
}

# notify 的反向断言（§9.1 / T7 的 API-32）：`cargo tree -i notify` 只许列出 cordis-runtime 与宿主 rscordis。
# notify 的**直接依赖方仍只有 cordis-runtime**（StdWatchDriver）；T3 起 rscordis 依赖 cordis-runtime，
# 而整 workspace 视角的 feature 统一会让 cordis-runtime 的默认 feature `std-watch` 打开，反向树就会
# 把 rscordis 一起列出来 —— 所以允许名单是这两处；rscordis **自己**的单包树里不许有 notify（第 15 条
# (c) 兜住：`cargo tree -p rscordis -e normal` 无 notify / cordis-plugin-hmr）。
# 正向侧由 FORBIDDEN 名单兜「成员的正**常**依赖树」（notify 在名单里，core / macros / loader / 五个
# 插件包都已断言过）；这里补的是「反向只有这两处」，并且**连开发依赖一起看**（`-e normal,dev`）：
# 谁再顺手加一条 notify 依赖（哪怕只进 `[dev-dependencies]`），这条立刻红。
check_notify_reverse() {
  local out names
  if ! tree_run -i notify -e normal,dev --prefix none --locked; then
    tail -5 "$TREE_ERR" >&2
    ng "notify 反向断言：cargo tree -i notify 失败（notify 依赖被删空不算过）"
    return
  fi
  out="$TREE_OUT"
  names=$(printf '%s\n' "$out" | awk '{print $1}' | grep -vx 'notify' | sort -u || true)
  local unexpected
  unexpected=$(printf '%s\n' "$names" | grep -Evx 'cordis-runtime|rscordis' || true)
  if [ -n "$unexpected" ]; then
    ng "notify 只允许 cordis-runtime（直接依赖方）与宿主 rscordis（经 cordis-runtime）依赖，但反向树里还列出：$(printf '%s' "$unexpected" | tr '\n' ' ')"
    return
  fi
  if ! grep -qx 'cordis-runtime' <<< "$names"; then
    ng "cargo tree -i notify 里没有 cordis-runtime（StdWatchDriver 的 notify 依赖被删空不算过）"
    return
  fi
  ok "notify 只在 cordis-runtime（直接依赖方）与宿主 rscordis（经 cordis-runtime）的依赖树里（§9.1 反向断言，含开发依赖 -e normal,dev）"
}

# wasmtime 的反向断言（M4 §9.1 + M5 §9.2 第 4 条，比方案原文更严：连开发依赖一起看，-e normal,dev，
# 与 notify 那条同口径）：`cargo tree -i wasmtime -e normal,dev` 只许列出 cordis-wasm、开了 wasm
# feature 的 cordis-runtime，以及宿主 rscordis（§9.2 第 4 条：rscordis 是 wasmtime 与 reqwest / ureq
# 的唯一新入口；T3 宿主接线起 rscordis 引 cordis-wasm 与 cordis-runtime）。
# 「尚未引入」（cargo tree -i 报 did not match any packages，M4 引入前的那一档）判绿；「出现在不该出现的
# crate 里」红；「cargo tree 因别的错失败」与「反向树成功却没有任何依赖方（断言变空）」也红。
check_wasmtime_reverse() {
  local out
  if ! tree_run -i wasmtime -e normal,dev --prefix none --locked; then
    if grep -q 'did not match any packages' "$TREE_ERR"; then
      ok "wasmtime 尚未在依赖树里（cargo tree -i 报 did not match any packages：此刻没有 wasmtime，断言不空转）"
      return
    fi
    tail -5 "$TREE_ERR" >&2
    ng "wasmtime 反向断言：cargo tree -i wasmtime 失败，且不是「尚未引入」的那条错误（判红）"
    return
  fi
  out="$TREE_OUT"
  local names unexpected
  names=$(printf '%s\n' "$out" | awk '{print $1}' | grep -vx 'wasmtime' | sort -u || true)
  if [ -z "$names" ]; then
    ng "cargo tree -i wasmtime 里没有任何依赖方（wasmtime 在树里却没有 cordis-* 指向它，反向断言变空不算过）"
    return
  fi
  unexpected=$(printf '%s\n' "$names" | grep -Evx 'cordis-wasm|cordis-runtime|rscordis' || true)
  if [ -n "$unexpected" ]; then
    ng "wasmtime 只允许 cordis-wasm（以及开了 wasm feature 的 cordis-runtime 与宿主 rscordis）依赖，但反向树里还列出：$(printf '%s' "$unexpected" | tr '\n' ' ')"
    return
  fi
  if ! grep -qx 'cordis-wasm' <<< "$names"; then
    ng "cargo tree -i wasmtime 里没有 cordis-wasm（wasmtime 只能经 cordis-wasm 引入）"
    return
  fi
  ok "wasmtime 只在 cordis-wasm（以及开了 wasm feature 的 cordis-runtime 与宿主 rscordis）的依赖树里（§9.1 + §9.2 第 4 条反向断言，含开发依赖 -e normal,dev）"
}

# wasmtime 的正向缺失断言（M4 §9.1，比方案原文更严：连开发依赖一起看，-e normal,dev，与 notify 同口径）：
# cordis-core / cordis-loader 的依赖树（含 [dev-dependencies]）里 grep 不到 wasmtime。两棵树都要真的拉到
# （tree_names_with_dev 失败即红、树为空也判红）才去 grep —— 此刻树里没有 wasmtime，PASS 是「两棵树都
# 拉到且里面确实没有它」，不是空跑；与上面的反向断言配套（反向往「只在 cordis-wasm」、正向往
# 「core / loader 必无（含开发依赖）」）。
check_wasmtime_absent_from_core_loader() {
  local crate names hits
  for crate in cordis-core cordis-loader; do
    if ! names=$(tree_names_with_dev "$crate"); then
      ng "$crate：cargo tree 失败（wasmtime 缺失断言不空转，判红）"
      return
    fi
    if [ -z "$names" ]; then
      ng "$crate：依赖树是空的（wasmtime 缺失断言会空转，判红）"
      return
    fi
    hits=$(printf '%s\n' "$names" | grep -x 'wasmtime' || true)
    if [ -n "$hits" ]; then
      ng "$crate 的依赖里出现 wasmtime（wasmtime 只许在 cordis-wasm；含开发依赖）"
      return
    fi
  done
  ok "cordis-core / cordis-loader 的依赖树（含开发依赖 -e normal,dev）里没有 wasmtime（§9.1 正向断言）"
}

# M5 §9.2 第 1 条（store 版）：下层与 5 个插件包的依赖树（含开发依赖）里没有 cordis-plugin-store。
# 反向方向只向下：数据层在最上层，下层不得反向依赖它。
check_lower_crates_do_not_depend_on_store() {
  local crate names hits
  local crates='cordis-core cordis-loader cordis-runtime cordis-wasm cordis-plugin-logger-console cordis-plugin-timer cordis-plugin-group cordis-plugin-include cordis-plugin-hmr'
  for crate in $crates; do
    if ! names=$(tree_names_with_dev "$crate"); then
      ng "$crate：cargo tree 失败（cordis-plugin-store 反向断言不空转，判红）"
      return
    fi
    if [ -z "$names" ]; then
      ng "$crate：依赖树是空的（cordis-plugin-store 反向断言会空转，判红）"
      return
    fi
    hits=$(printf '%s
' "$names" | grep -x 'cordis-plugin-store' || true)
    if [ -n "$hits" ]; then
      ng "$crate 的依赖里出现 cordis-plugin-store（新数据层只在最上层，下层不得反向依赖它）"
      return
    fi
  done
  ok "cordis-core / cordis-loader / cordis-runtime / cordis-wasm / 5 个插件包的依赖树（含开发依赖 -e normal,dev）里没有 cordis-plugin-store（M5 §9.2 第 1 条）"
}

# M5 §9.2 第 3 条：数据层（cordis-plugin-store）的依赖树（含开发依赖）里没有 tokio / wasmtime / ureq / clap。
check_store_dependency_surface() {
  local names hits
  if ! names=$(tree_names_with_dev cordis-plugin-store); then
    ng "cordis-plugin-store：cargo tree 失败（依赖面断言不空转，判红）"
    return
  fi
  if [ -z "$names" ]; then
    ng "cordis-plugin-store：依赖树是空的（依赖面断言会空转，判红）"
    return
  fi
  hits=$(printf '%s
' "$names" | grep -Ex 'tokio|wasmtime|ureq|clap' | sort -u || true)
  if [ -n "$hits" ]; then
    ng "cordis-plugin-store 的依赖里出现禁止的 crate（数据层不背运行时 / 网络 / 命令面）：$(printf '%s' "$hits" | tr '
' ' ')"
    return
  fi
  ok "cordis-plugin-store：依赖树（含开发依赖 -e normal,dev）里没有 tokio / wasmtime / ureq / clap（M5 §9.2 第 3 条）"
}

# M5 §9.2 第 1 条（rscordis 版，T2 加）：下层 9 个成员 + 数据层 cordis-plugin-store 的依赖树
# （含开发依赖）里没有 rscordis。CLI 只在最上层，反向依赖会让内核 / 插件包 / 数据层背上命令面。
check_lower_crates_do_not_depend_on_rscordis() {
  local crate names hits
  local crates='cordis-core cordis-loader cordis-runtime cordis-wasm cordis-plugin-logger-console cordis-plugin-timer cordis-plugin-group cordis-plugin-include cordis-plugin-hmr cordis-plugin-store'
  for crate in $crates; do
    if ! names=$(tree_names_with_dev "$crate"); then
      ng "$crate：cargo tree 失败（rscordis 反向断言不空转，判红）"
      return
    fi
    if [ -z "$names" ]; then
      ng "$crate：依赖树是空的（rscordis 反向断言会空转，判红）"
      return
    fi
    hits=$(printf '%s\n' "$names" | grep -x 'rscordis' || true)
    if [ -n "$hits" ]; then
      ng "$crate 的依赖里出现 rscordis（CLI 只在最上层，下层与数据层不得反向依赖它）"
      return
    fi
  done
  ok "cordis-core / cordis-loader / cordis-runtime / cordis-wasm / 5 个插件包 / cordis-plugin-store 的依赖树（含开发依赖 -e normal,dev）里没有 rscordis（M5 §9.2 第 1 条 rscordis 版）"
}

# M5 §9.1 / §9.2 第 4 条的 rscordis 依赖面（T3 改准、T8 放行 ureq；见顶部第 15 条）：
#   (a) cordis-* 成员只允许宿主必需的那七个；
#   (b) 网络客户端只放行 ureq（T8 索引抓取）：没有 reqwest / hyper（ureq 的反向断言另见 check_ureq_reverse）；
#   (c) 没开 std-watch：没有 notify / cordis-plugin-hmr。
# T3 起 rscordis 是宿主（§5.5），tokio / mio / rustix / wasmtime 都是预期依赖（§9.2 第 4 条 / §9.1），
# 所以不再套 FORBIDDEN 的 check_tree（那条是给内核 / 装载层 / 插件包 / 数据层用的）。
check_rscordis_dependency_surface() {
  local names
  if ! names=$(tree_names rscordis); then
    ng "rscordis：cargo tree 失败（依赖面断言不空转，判红）"
    return
  fi
  if [ -z "$names" ]; then
    ng "rscordis：依赖树是空的（依赖面断言会空转，判红）"
    return
  fi
  local allowed_cordis='rscordis|cordis-core|cordis-core-macros|cordis-loader|cordis-runtime|cordis-wasm|cordis-plugin-store|cordis-plugin-timer'
  local stray
  stray=$(printf '%s\n' "$names" | grep -E '^cordis-' | grep -Evx "$allowed_cordis" | sort -u || true)
  if [ -n "$stray" ]; then
    ng "rscordis 的正常依赖里出现范围外的 cordis-* 成员（只允许 core / core-macros / loader / runtime / wasm / plugin-store / plugin-timer）：$(printf '%s' "$stray" | tr '\n' ' ')"
    return
  fi
  local http
  http=$(printf '%s\n' "$names" | grep -Ex 'reqwest|hyper' | sort -u || true)
  if [ -n "$http" ]; then
    ng "rscordis 的正常依赖里出现网络客户端 crate（reqwest / hyper 仍禁；ureq 是 T8 索引抓取按 §9.2 第 4 条放行的唯一一个，见 ureq 反向断言）：$(printf '%s' "$http" | tr '\n' ' ')"
    return
  fi
  local watch
  watch=$(printf '%s\n' "$names" | grep -Ex 'notify|cordis-plugin-hmr' | sort -u || true)
  if [ -n "$watch" ]; then
    ng "rscordis 的正常依赖里出现文件监听（notify / cordis-plugin-hmr）：宿主接线用不到，别靠 cordis-runtime 的默认 feature 把 std-watch 带进来（只开 std-fs + wasm）"
    return
  fi
  ok "rscordis 的依赖面（§9.1 / §9.2 第 4 条，T3 宿主 + T8 索引抓取）：cordis-* 只到 core / core-macros / loader / runtime / wasm / plugin-store / plugin-timer，无 reqwest / hyper（ureq 只放行给 rscordis 的索引抓取），无 notify / cordis-plugin-hmr"
}

# ureq 的反向断言（T8 / M5 §9.2 第 4 条：索引抓取引入 ureq，只进 rscordis；P1-03 / T3 / ADR v1.1 的 G1
# 再加传输 crate `dsh-transport-ureq` —— 它是 ureq 的第二个依赖方，端口在 dsh-core、实现在它这里）：
# `cargo tree -i ureq -e normal,dev` 只许列出宿主 rscordis 与传输 crate dsh-transport-ureq（两处都要在）；
# 反向树空（ureq 在树里却没有依赖方）、缺任一处、「出现在别的成员里」都判红 —— 与 notify / wasmtime 的
# 反向断言同一口径（含开发依赖）。
check_ureq_reverse() {
  local out names unexpected
  if ! tree_run -i ureq -e normal,dev --prefix none --locked; then
    tail -5 "$TREE_ERR" >&2
    ng "ureq 反向断言：cargo tree -i ureq 失败（ureq 依赖被删空不算过）"
    return
  fi
  out="$TREE_OUT"
  names=$(printf '%s\n' "$out" | awk '{print $1}' | grep -vx 'ureq' | sort -u || true)
  if [ -z "$names" ]; then
    ng "cargo tree -i ureq 里没有任何依赖方（ureq 在树里却没有 crate 指向它，反向断言变空不算过）"
    return
  fi
  unexpected=$(printf '%s\n' "$names" | grep -Evx 'rscordis|dsh-transport-ureq' || true)
  if [ -n "$unexpected" ]; then
    ng "ureq 只允许 rscordis（索引抓取）与 dsh-transport-ureq（P1-03 传输实现，ADR v1.1 G1）依赖，但反向树里还列出：$(printf '%s' "$unexpected" | tr '\n' ' ')"
    return
  fi
  if ! grep -qx 'rscordis' <<< "$names"; then
    ng "cargo tree -i ureq 里没有 rscordis（索引抓取的 ureq 依赖被删空不算过）"
    return
  fi
  if ! grep -qx 'dsh-transport-ureq' <<< "$names"; then
    ng "cargo tree -i ureq 里没有 dsh-transport-ureq（传输 crate 的 ureq 依赖被删空不算过）"
    return
  fi
  ok "ureq 只在 rscordis 与 dsh-transport-ureq 的依赖树里（§9.2 第 4 条 + P1-03 / ADR v1.1 G1 反向断言，含开发依赖 -e normal,dev）"
}

check_tree cordis-core
check_macros_tree
check_tree cordis-loader
# P1-01 / T1（方案 §4.4 第 3 条 + §9.3，第 16 条）+ P1-02 / T3（方案 §10.2 ②）：产品层 crate dsh-core 的
# 正向依赖面 —— 深度 1 的直接依赖确实且只有 cordis-core / serde / serde_json / zstd（zstd 是 P1-02 / T3 加
# 的压缩依赖，按 §10.2 ② 只加这一个）；正常依赖树只允许 cordis-core（+ 它的传递 proc-macro 与
# futures-util）、serde / serde_json 与 zstd 一圈（zstd-safe / zstd-sys）—— 构建期依赖（cc / jobserver /
# pkg-config）不在 -e normal 树里，由 Cargo.toml / Cargo.lock 看住。产品层只向上依赖内核，不碰 loader /
# runtime / wasm / 插件包 / 数据层 / CLI，也不背异步运行时 / HTTP / fs crate（不变式 1 / 6 的同一口径）。
check_dsh_core_tree() {
  local depth1 direct unexpected names stray
  if ! tree_run -p dsh-core -e normal --prefix none --depth 1 --locked; then
    tail -5 "$TREE_ERR" >&2
    ng "dsh-core：cargo tree --depth 1 失败"
    return
  fi
  depth1="$TREE_OUT"
  direct=$(printf '%s\n' "$depth1" | awk '{print $1}')
  unexpected=$(printf '%s\n' "$direct" | grep -vx 'dsh-core' | grep -Evx 'cordis-core|serde|serde_json|zstd' | sort -u || true)
  if [ -n "$unexpected" ]; then
    ng "dsh-core 的直接依赖超出 cordis-core / serde / serde_json / zstd：$(printf '%s' "$unexpected" | tr '\n' ' ')"
    return
  fi
  local needed
  for needed in cordis-core serde serde_json; do
    if ! grep -qx "$needed" <<< "$direct"; then
      ng "dsh-core 的直接依赖里缺 $needed（依赖被删空不算过）"
      return
    fi
  done
  if ! names=$(tree_names dsh-core); then
    ng "dsh-core：cargo tree 失败"
    return
  fi
  if [ -z "$names" ]; then
    ng "dsh-core：依赖树是空的（正向依赖面断言会空转，判红）"
    return
  fi
  # P1-02 / T3（方案 §10.2 ②）：允许面加 `zstd` 一个（连同它的传递 `zstd-safe` / `zstd-sys`），其余口径不动。
  local allowed='dsh-core|cordis-core|cordis-core-macros|serde|serde_core|serde_derive|serde_json|itoa|memchr|zmij|futures-util|futures-core|futures-task|pin-project-lite|slab|proc-macro2|quote|syn|unicode-ident|zstd|zstd-safe|zstd-sys'
  stray=$(printf '%s\n' "$names" | grep -Evx "$allowed" | sort -u || true)
  if [ -n "$stray" ]; then
    ng "dsh-core 的正常依赖里出现允许面之外的 crate：$(printf '%s' "$stray" | tr '\n' ' ')"
    return
  fi
  ok "dsh-core：直接依赖确实且只有 cordis-core / serde / serde_json / zstd，正常依赖树只到 cordis-core（+ 传递的 proc-macro / futures-util）、serde / serde_json 与 zstd 一圈（zstd-safe / zstd-sys），无 tokio / 异步运行时 / HTTP / fs crate（P1-01 §4.4 第 3 条 + §9.3 + P1-02 §10.2 ②）"
}

# P1-02 / T3（方案 §10.2 ② / §5.7）：dsh-core 的**压缩依赖面** —— 正向只加 `zstd` 一个（连同它的传递
# `zstd-safe` / `zstd-sys`），其余仍禁（不含 tokio / 异步运行时 / wasmtime / notify / HTTP / 别的 fs crate）。
# 这条是本卡的**第 18 条**（PASS 23 → 24）：`check_dsh_core_tree` 那条只把允许面放宽到 zstd 一圈，
# 这一条正向断言「zstd 真的在树里」（删空不算过）+ 反向断言「其余禁项一个都没进来」。
# `cargo tree -e normal` 只列正常依赖，所以构建依赖（cc / jobserver / pkg-config）不在这一条里；
# 它们由 Cargo.toml 的直接依赖断言与 Cargo.lock 看住。
check_dsh_core_compression_surface() {
  local names missing stray
  if ! names=$(tree_names dsh-core); then
    ng "dsh-core：cargo tree 失败（压缩依赖面断言不空转，判红）"
    return
  fi
  if [ -z "$names" ]; then
    ng "dsh-core：依赖树是空的（压缩依赖面断言会空转，判红）"
    return
  fi
  missing=""
  for needed in zstd zstd-safe zstd-sys; do
    if ! grep -qx "$needed" <<< "$names"; then
      missing="$missing $needed"
    fi
  done
  if [ -n "$missing" ]; then
    ng "dsh-core 的正常依赖树里缺 zstd 一圈:$(printf '%s' "$missing")（zstd 档的编解码要它；依赖被删空不算过）"
    return
  fi
  stray=$(printf '%s\n' "$names" | grep -Ex "$FORBIDDEN|wasmtime" | sort -u || true)
  if [ -n "$stray" ]; then
    ng "dsh-core 的正常依赖里出现压缩面之外的禁项：$(printf '%s' "$stray" | tr '\n' ' ')"
    return
  fi
  ok "dsh-core：压缩依赖面只加 zstd（+ 传递 zstd-safe / zstd-sys），正常依赖树里仍无 tokio / 异步运行时 / wasmtime / notify / HTTP / 别的 fs crate（P1-02 §10.2 ② + §5.7）"
}

# P1-01 / T1（方案 §4.4 第 2 条 + §9.3，第 17 条）：内核不反向依赖产品层 —— cordis-core / cordis-loader /
# cordis-runtime / cordis-wasm 的依赖树（含开发依赖 -e normal,dev）里没有 dsh-core（产品层只向上依赖内核）。
check_kernel_crates_do_not_depend_on_dsh_core() {
  local crate names hits
  local crates='cordis-core cordis-loader cordis-runtime cordis-wasm'
  for crate in $crates; do
    if ! names=$(tree_names_with_dev "$crate"); then
      ng "$crate：cargo tree 失败（dsh-core 反向断言不空转，判红）"
      return
    fi
    if [ -z "$names" ]; then
      ng "$crate：依赖树是空的（dsh-core 反向断言会空转，判红）"
      return
    fi
    hits=$(printf '%s\n' "$names" | grep -x 'dsh-core' || true)
    if [ -n "$hits" ]; then
      ng "$crate 的依赖树（含开发依赖 -e normal,dev）里出现 dsh-core（产品层只向上依赖内核，内核不得反向依赖它）"
      return
    fi
  done
  ok "cordis-core / cordis-loader / cordis-runtime / cordis-wasm 的依赖树（含开发依赖 -e normal,dev）里没有 dsh-core（P1-01 §4.4 第 2 条 + §9.3）"
}

# P1-03 / T1（拆解计划 §5 集成点 6 / 技术方案 §4.1 + §8 第 10 / 13 条，第 19 条）：样例 provider
# `dsh-provider-echo` 的依赖面 —— 正向只到 dsh-core / cordis-core（+ serde_json 与它们的传递闭包），
# 反向内核四 crate 与 dsh-core 都不依赖它（样例夹具不进产品面）。allowed 白名单按实跑
# `cargo tree -p dsh-provider-echo -e normal`（2026-12-26）落，不猜。
check_echo_provider_surface() {
  local depth1 direct unexpected names stray needed crate names_dev
  if ! tree_run -p dsh-provider-echo -e normal --prefix none --depth 1 --locked; then
    tail -5 "$TREE_ERR" >&2
    ng "dsh-provider-echo：cargo tree --depth 1 失败"
    return
  fi
  depth1="$TREE_OUT"
  direct=$(printf '%s\n' "$depth1" | awk '{print $1}')
  unexpected=$(printf '%s\n' "$direct" | grep -vx 'dsh-provider-echo' | grep -Evx 'dsh-core|cordis-core|serde_json' | sort -u || true)
  if [ -n "$unexpected" ]; then
    ng "dsh-provider-echo 的直接依赖超出 dsh-core / cordis-core / serde_json：$(printf '%s' "$unexpected" | tr '\n' ' ')"
    return
  fi
  for needed in dsh-core cordis-core serde_json; do
    if ! grep -qx "$needed" <<< "$direct"; then
      ng "dsh-provider-echo 的直接依赖里缺 $needed（依赖被删空不算过）"
      return
    fi
  done
  if ! names=$(tree_names dsh-provider-echo); then
    ng "dsh-provider-echo：cargo tree 失败"
    return
  fi
  if [ -z "$names" ]; then
    ng "dsh-provider-echo：依赖树是空的（正向依赖面断言会空转，判红）"
    return
  fi
  local allowed='dsh-provider-echo|dsh-core|cordis-core|cordis-core-macros|serde|serde_core|serde_derive|serde_json|itoa|memchr|zmij|futures-util|futures-core|futures-task|pin-project-lite|slab|proc-macro2|quote|syn|unicode-ident|zstd|zstd-safe|zstd-sys'
  stray=$(printf '%s\n' "$names" | grep -Evx "$allowed" | sort -u || true)
  if [ -n "$stray" ]; then
    ng "dsh-provider-echo 的正常依赖里出现允许面之外的 crate：$(printf '%s' "$stray" | tr '\n' ' ')"
    return
  fi
  stray=$(printf '%s\n' "$names" | grep -Ex "$FORBIDDEN|wasmtime" | sort -u || true)
  if [ -n "$stray" ]; then
    ng "dsh-provider-echo 的正常依赖里出现禁项：$(printf '%s' "$stray" | tr '\n' ' ')"
    return
  fi
  for crate in cordis-core cordis-loader cordis-runtime cordis-wasm dsh-core; do
    if ! names_dev=$(tree_names_with_dev "$crate"); then
      ng "$crate：cargo tree 失败（dsh-provider-echo 反向断言不空转，判红）"
      return
    fi
    if [ -z "$names_dev" ]; then
      ng "$crate：依赖树是空的（dsh-provider-echo 反向断言会空转，判红）"
      return
    fi
    if grep -qx 'dsh-provider-echo' <<< "$names_dev"; then
      ng "$crate 的依赖树（含开发依赖 -e normal,dev）里出现 dsh-provider-echo（样例 provider 不进产品面 / 内核，不得反向依赖它）"
      return
    fi
  done
  ok "dsh-provider-echo：直接依赖确实且只有 dsh-core / cordis-core / serde_json，正常依赖树只到 dsh-core / cordis-core（+ serde_json 与 zstd 一圈的传递闭包），无 tokio / 异步运行时 / wasmtime / HTTP / fs crate；内核四 crate 与 dsh-core 的依赖树（含开发依赖）里都没有 dsh-provider-echo（P1-03 §4.1 / §8 第 10 / 13 条 + 拆解计划 §5 集成点 6）"
}

# P1-03 / T3（拆解计划 §5 集成点 6 / ADR v1.1 的 G4 / 技术方案 §8 第 10 条，第 20 条）：传输 crate
# `dsh-transport-ureq` 的依赖面 —— 正向只到 dsh-core + ureq 的传递闭包（没有 cordis-loader / cordis-runtime /
# cordis-wasm / 别的 HTTP 客户端 / 异步运行时 / fs crate），反向内核四 crate 与 dsh-core 都不依赖它。
# allowed 白名单按实跑 `cargo tree -p dsh-transport-ureq -e normal`（2026-12-27）落，不猜。
check_transport_ureq_surface() {
  local depth1 direct unexpected names stray needed crate names_dev
  if ! tree_run -p dsh-transport-ureq -e normal --prefix none --depth 1 --locked; then
    tail -5 "$TREE_ERR" >&2
    ng "dsh-transport-ureq：cargo tree --depth 1 失败"
    return
  fi
  depth1="$TREE_OUT"
  direct=$(printf '%s\n' "$depth1" | awk '{print $1}')
  unexpected=$(printf '%s\n' "$direct" | grep -vx 'dsh-transport-ureq' | grep -Evx 'dsh-core|ureq' | sort -u || true)
  if [ -n "$unexpected" ]; then
    ng "dsh-transport-ureq 的直接依赖超出 dsh-core / ureq：$(printf '%s' "$unexpected" | tr '\n' ' ')"
    return
  fi
  for needed in dsh-core ureq; do
    if ! grep -qx "$needed" <<< "$direct"; then
      ng "dsh-transport-ureq 的直接依赖里缺 $needed（依赖被删空不算过）"
      return
    fi
  done
  if ! names=$(tree_names dsh-transport-ureq); then
    ng "dsh-transport-ureq：cargo tree 失败"
    return
  fi
  if [ -z "$names" ]; then
    ng "dsh-transport-ureq：依赖树是空的（正向依赖面断言会空转，判红）"
    return
  fi
  local allowed='dsh-transport-ureq|dsh-core|cordis-core|cordis-core-macros|serde|serde_core|serde_derive|serde_json|itoa|memchr|zmij|futures-util|futures-core|futures-task|pin-project-lite|slab|proc-macro2|quote|syn|unicode-ident|zstd|zstd-safe|zstd-sys|ureq|rustls|rustls-pki-types|rustls-webpki|webpki-roots|ring|untrusted|zeroize|subtle|getrandom|libc|cfg-if|once_cell|log|base64|form_urlencoded|percent-encoding|idna|idna_adapter|url|utf8_iter|utf_types|icu_collections|icu_locale_core|icu_normalizer|icu_normalizer_data|icu_properties|icu_properties_data|icu_provider|displaydoc|smallvec|stable_deref_trait|synstructure|tinystr|potential_utf|litemap|writeable|yoke|yoke-derive|zerofrom|zerofrom-derive|zerotrie|zerovec|zerovec-derive'
  stray=$(printf '%s\n' "$names" | grep -Evx "$allowed" | sort -u || true)
  if [ -n "$stray" ]; then
    ng "dsh-transport-ureq 的正常依赖里出现允许面之外的 crate：$(printf '%s' "$stray" | tr '\n' ' ')"
    return
  fi
  # FORBIDDEN 去掉 ureq 那一项（这个 crate 就是为了 ureq 而存在；从上面的 FORBIDDEN 派生，不手抄第二份）：
  # 其余禁项（另一个 HTTP 客户端 / 异步运行时 / wasmtime / notify / fs crate）一个都不许进树。
  local forbidden_here="${FORBIDDEN/|ureq/}"
  stray=$(printf '%s\n' "$names" | grep -Ex "$forbidden_here|wasmtime" | sort -u || true)
  if [ -n "$stray" ]; then
    ng "dsh-transport-ureq 的正常依赖里出现禁项：$(printf '%s' "$stray" | tr '\n' ' ')"
    return
  fi
  for crate in cordis-core cordis-loader cordis-runtime cordis-wasm dsh-core; do
    if ! names_dev=$(tree_names_with_dev "$crate"); then
      ng "$crate：cargo tree 失败（dsh-transport-ureq 反向断言不空转，判红）"
      return
    fi
    if [ -z "$names_dev" ]; then
      ng "$crate：依赖树是空的（dsh-transport-ureq 反向断言会空转，判红）"
      return
    fi
    if grep -qx 'dsh-transport-ureq' <<< "$names_dev"; then
      ng "$crate 的依赖树（含开发依赖 -e normal,dev）里出现 dsh-transport-ureq（传输实现不进产品面 / 内核，不得反向依赖它）"
      return
    fi
  done
  ok "dsh-transport-ureq：直接依赖确实且只有 dsh-core / ureq，正常依赖树只到 dsh-core 与 ureq 的传递闭包，无 cordis-loader / cordis-runtime / cordis-wasm / 别的 HTTP 客户端 / 异步运行时 / wasmtime / fs crate；内核四 crate 与 dsh-core 的依赖树（含开发依赖）里都没有 dsh-transport-ureq（P1-03 §8 第 10 条 + ADR v1.1 G4 + 拆解计划 §5 集成点 6）"
}

# P1-01 / T1（方案 §4.4 第 2 / 3 条 + §9.3）：产品层 dsh-core 的两条依赖边界（正向允许面 + 内核不反向依赖）。
check_dsh_core_tree
check_dsh_core_compression_surface
check_kernel_crates_do_not_depend_on_dsh_core
# P1-03 / T1（拆解计划 §5 集成点 6）：样例 provider crate dsh-provider-echo 的依赖面（第 19 条）。
check_echo_provider_surface
# P1-03 / T3（拆解计划 §5 集成点 6 + ADR v1.1 G4）：传输 crate dsh-transport-ureq 的依赖面（第 20 条）。
check_transport_ureq_surface

# M3 的插件包逐包断言（方案 §9.1：五个插件包各自的正常依赖树同口径，逐卡自带一条）：
# timer 与 logger-console 都只到 cordis-core（+ serde_json）。
check_tree cordis-plugin-logger-console
check_tree cordis-plugin-timer
# M3 工作项 1 的两个薄壳插件包：只到装载层（各自一条正向 tree 断言）。
check_shell_tree cordis-plugin-group
check_shell_tree cordis-plugin-include
# M3 工作项 4 的 hmr 插件包：正常依赖只到 core / loader / timer / serde_json（一条正向 tree 断言 + 范围断言）。
check_hmr_tree
# M3 的 T7（API-32）：notify 只许 cordis-runtime（直接依赖方）与宿主 rscordis（经 cordis-runtime）依赖（一条反向断言）。
check_notify_reverse
# M4 §9.1 + M5 §9.2 第 4 条的 wasmtime 两条：反向只许 cordis-wasm（+ 开了 wasm feature 的 cordis-runtime
# 与宿主 rscordis），以及 cordis-core / cordis-loader 的正常依赖树里没有 wasmtime。
check_wasmtime_reverse
check_wasmtime_absent_from_core_loader
# M5 §9.2 的 store 三条（第 1 条 store 版 + 同口径 tree 断言 + 第 3 条）：
check_lower_crates_do_not_depend_on_store
check_tree cordis-plugin-store
check_store_dependency_surface
# M5 §9.1 / §9.2 的 rscordis 两条（第 1 条的 rscordis 版 + 第 15 条的依赖面三条断言，T3 改准）：
check_lower_crates_do_not_depend_on_rscordis
check_rscordis_dependency_surface
# T8：ureq 的反向断言（索引抓取引入的 ureq 只到 rscordis，§9.2 第 4 条）。
check_ureq_reverse

# 代码面：std::fs / std::process / std::net 只允许出现在 crates/cordis-runtime/（不变式 6），
# 外加 M5 §9.2 第 2 条的白名单：crates/cordis-plugin-store/ 只放行 std::fs（process / net 仍只在
# runtime），crates/rscordis/ 三者都允许（工具适配器要 std::process、自己的落盘要 std::fs）；
# 再加 P1-02 §10.2 ① / D-P1-02-02 的白名单：crates/dsh-core/src/session_persistence_jsonl/ 只放行 std::fs
# （JSONL 后端的 std store）；crates/dsh-core/tests/ 放行 std::fs + std::process（真起第二个进程的跨进程用例，
# P1-02 / T4 的 A 口径）；两处的 std::net 都仍不许进 dsh-core。
# 再加 P1-03 / T3 / ADR v1.1 的 G2 白名单：crates/dsh-transport-ureq/tests/ 放行 std::net（真 ureq 打本机
# 回环服务；**只有 tests/ 放行，src/ 仍禁**，这里的 std::fs / std::process 也仍禁）。
# 再加 P1-07 §8 I8 的白名单：crates/dsh-core/src/sandbox/ 只放行 std::fs（roots + 诊断两处要碰盘：
# canonical / stat 与 workdir 探测），**std::process / std::net 仍禁**（I8：sandbox_local 不 use std::process）。
# 再加 P1-07 / T2 的白名单：crates/dsh-core/src/fs_local/ 只放行 std::fs（本地后端的目标解析、读 / 写 /
# 删 / 移与原子发布都要碰文件系统；**std::process / std::net 仍禁** —— I8 只放行 std::fs）。
# 再加 P1-07 / T5 的白名单：crates/dsh-core/src/fs_sandbox/ 只放行 std::fs（围栏的包含判定要 stat 根与
# 祖先并比 (dev, ino) 身份；**std::process / std::net 仍禁** —— I8 只放行 std::fs）。
PATTERN='std::(fs|process|net)|std::\{[^}]*\b(fs|process|net)\b'
FORBIDDEN_KIND='std::(process|net)|std::\{[^}]*\b(process|net)\b'
FS_PROC_KIND='std::(fs|process)|std::\{[^}]*\b(fs|process)\b'
NET_KIND='std::net|std::\{[^}]*\bnet\b'
hits=$(grep -rnE "$PATTERN" crates/ || true)
others=$(printf '%s\n' "$hits" | grep -v '^crates/cordis-runtime/' | grep -v '^$' || true)
store_forbidden=$(printf '%s\n' "$others" | grep '^crates/cordis-plugin-store/' | grep -E "$FORBIDDEN_KIND" || true)
dsh_core_forbidden=$(printf '%s\n' "$others" | grep '^crates/dsh-core/src/session_persistence_jsonl/' | grep -E "$FORBIDDEN_KIND" || true)
dsh_core_sandbox_forbidden=$(printf '%s\n' "$others" | grep '^crates/dsh-core/src/sandbox/' | grep -E "$FORBIDDEN_KIND" || true)
dsh_core_fs_local_forbidden=$(printf '%s\n' "$others" | grep '^crates/dsh-core/src/fs_local/' | grep -E "$FORBIDDEN_KIND" || true)
dsh_core_fs_sandbox_forbidden=$(printf '%s\n' "$others" | grep '^crates/dsh-core/src/fs_sandbox/' | grep -E "$FORBIDDEN_KIND" || true)
dsh_core_tests_net=$(printf '%s\n' "$others" | grep '^crates/dsh-core/tests/' | grep -E "$NET_KIND" || true)
transport_tests_forbidden=$(printf '%s\n' "$others" | grep '^crates/dsh-transport-ureq/tests/' | grep -E "$FS_PROC_KIND" || true)
others=$(printf '%s\n' "$others" | grep -v '^crates/cordis-plugin-store/' | grep -v '^crates/rscordis/' \
  | grep -v '^crates/dsh-core/src/session_persistence_jsonl/' | grep -v '^crates/dsh-core/src/sandbox/' \
  | grep -v '^crates/dsh-core/src/fs_local/' | grep -v '^crates/dsh-core/src/fs_sandbox/' \
  | grep -v '^crates/dsh-core/tests/' | grep -v '^crates/dsh-transport-ureq/tests/' || true)
if [ -n "$others" ] || [ -n "$store_forbidden" ] || [ -n "$dsh_core_forbidden" ] || [ -n "$dsh_core_sandbox_forbidden" ] || [ -n "$dsh_core_fs_local_forbidden" ] || [ -n "$dsh_core_fs_sandbox_forbidden" ] || [ -n "$dsh_core_tests_net" ] || [ -n "$transport_tests_forbidden" ]; then
  ng "std::fs / std::process / std::net 出现在白名单之外（runtime 全部；store 只放行 std::fs；dsh-core 的 session_persistence_jsonl/、src/sandbox/、src/fs_local/ 与 src/fs_sandbox/ 各只放行 std::fs、tests/ 放行 std::fs + std::process、std::net 仍禁；dsh-transport-ureq 的 tests/ 只放行 std::net、src/ 三者都禁；rscordis 三者都放行）："
  printf '%s\n' "$others" "$store_forbidden" "$dsh_core_forbidden" "$dsh_core_sandbox_forbidden" "$dsh_core_fs_local_forbidden" "$dsh_core_fs_sandbox_forbidden" "$dsh_core_tests_net" "$transport_tests_forbidden" | grep -v '^$' || true
else
  ok "std::fs 只命中 crates/cordis-runtime/、crates/cordis-plugin-store/、crates/rscordis/ 与 crates/dsh-core/{src/session_persistence_jsonl,src/sandbox,src/fs_local,src/fs_sandbox,tests}/（sandbox 的 std::fs 是 P1-07 §8 I8 的允许面：roots + 诊断；fs_local 的 std::fs 是 P1-07 / T2 的允许面：目标解析 / 读 / 写 / 删 / 移 / 原子发布；fs_sandbox 的 std::fs 是 P1-07 / T5 的允许面：包含判定的 stat 与 (dev, ino) 身份）；std::process 只在 crates/cordis-runtime/、crates/rscordis/ 与 crates/dsh-core/tests/（真起第二个进程的跨进程用例，P1-02 / T4 的 A 口径；sandbox、fs_local 与 fs_sandbox 里仍禁 —— I8）；std::net 只在 crates/cordis-runtime/、crates/rscordis/ 与 crates/dsh-transport-ureq/tests/（真 ureq 打本机回环服务，P1-03 / T3 的 G2；src/ 仍禁）（不变式 6 + M5 §9.2 第 2 条 + P1-02 §10.2 ① + ADR v1.1 G2 + P1-07 §8 I8）"
fi

echo
echo "# 结果：PASS $pass / FAIL $fail"
if [ "$fail" -ne 0 ]; then
  echo "check-deps 失败：$fail 项"
  exit 1
fi
