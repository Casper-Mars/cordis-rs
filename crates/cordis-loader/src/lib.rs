//! # cordis-loader
//!
//! Cordis V4 的**装载层**（M2）：entry 树 / patch / include / YAML / 解析 / 观察，以及宿主注入的
//! 两个接缝 —— 文件访问（API-21）与模块解析（API-22）。已落地各面（按模块列）：
//!
//! - [`fs`]（API-21）：文件访问接缝 [`fs::FileStore`] 与 [`fs::MemoryFileStore`]；
//! - [`resolve`]（API-22）：模块解析接缝 [`resolve::PluginResolver`] / [`resolve::StaticResolver`]、
//!   内置名 [`resolve::Builtins`] 与 [`resolve::resolve_name`]；
//! - [`value`]：共享配置值 [`value::ConfigValue`]（`Rc` 共享节点、整数与浮点分开存、到
//!   `serde_json::Value` 的边界转换显式）；
//! - [`yaml`]：YAML 1.2 core 解析（`.json` 走同一条解析）、1 基行 / 列且列按 UTF-16 的源码位置、
//!   `!!js` 只识别不求值（`config.expression_unsupported`）；
//! - [`emit`]：两条写回路径共用的 serializer 骨架——[`emit::stringify_entries`] 不输出 alias，
//!   [`emit::dump_include`] 保留共享节点输出 `&anchor` / `*alias`，差别只有 [`emit::AliasPolicy`] 一个开关；
//! - [`locate`]：选项路径到源位置的三支（文件 / patch 覆盖 / patch 内嵌）+ 「运行时改过还没落盘」无位置；
//! - [`isolation`]（L4 / S-LD-09）：entry 级 `isolate` / `intercept` 的 realm —— `LocalRealm`
//!   （entry 私有）与 `GlobalRealm`（同 label 共享、按引用回收），两张表写进 entry 节点的
//!   [`cordis_core::ScopeCell`]（换表后已存在的 fiber 立刻看见；找不到实现的搬运判定给 warn）；
//! - [`group`]（L5 / S-LD-07）：`cordis:group` 载体插件（组 entry 的 `config` 是子 entry 列表，
//!   按 id 增 / 改 / 删子项；父组停用时子项一起停；组自身恒 enabled；树构造时默认登记）；
//! - [`mod@include`]（L6 / L3；设计 §8.3 / §8.4）：`cordis:include` 载体与文件树 —— `path` 相对
//!   `base_url` 解析与扩展名校验、读 → 解析 → 顶层数组 / 条目对象形状校验（`ConfigFileError` 的
//!   `stage = read / parse / validate`，`!!js` 走 `config.expression_unsupported`）、缺文件时用
//!   `initial` 写盘再读、`ensure_insert_ids`、匿名 id 复用（[`tree::AnonymousIds`]）、每次切树都
//!   `apply_patches` 重放、`root.update(tree)` 的最小化重挂；journal 数据模型在本模块的
//!   [`include::journal`] 子模块（`record` / `merge_records` / `restore` / `reconcile`（文件赢）/
//!   `apply_journal`），读 / 写 / drain 的接线在 [`include::Include`]（`refresh` / `flush` / `stop`
//!   三个外部入口；树侧变更经 `EntryTree::with_commit` 进 journal，写回经 `FileStore::write(expected)`）；
//! - [`entry`]（API-15）：entry 选项 [`entry::EntryOptions`] 与校验 [`entry::validate_options`]（先校验后改树、
//!   失败零副作用；[`entry::EntryValidationError`] 的 `formatIssues` / `Locate` 形状）、entry 节点
//!   [`entry::Entry`]（disabled 沿父链判定、inject 合并进 fiber 依赖、按 `resolve_name` +
//!   `PluginFactory::spawn` 建 fiber）；
//! - [`tree`]（API-15）：[`tree::EntryTree`] / [`tree::EntryGroup`] / [`entry::Entry`] 的 create / update /
//!   remove 与跨树移动（先查目标占用再动两棵树、报两次）、[`tree::EntryChange`] 报告形状、`ensure_id` 与
//!   [`tree::AnonymousIds`] 的匿名 id 复用（S-LD-02）、`internal/plugin` 的 inject 合并（Pending 视图）
//!   与 **8 分支自 dispose 判定**（Disposed 视图，§8.9 / S-LD-05）；
//! - **重装入口**（API-26；D-M3-07 / D-M3-17）：[`tree::EntryTree::reload_entry`]（按 `name` 重新解析）
//!   与 [`tree::EntryTree::reload_entry_with`]（装显式指定的工厂，回滚用）一次只动一条 entry：取产物
//!   → 发 `loader/partial-dispose`（`active = true`）→ 摘根 fiber 句柄再停旧实例 → 走
//!   [`entry::Entry::update`] 第 7 步那同一个 `Entry::init` 装新实例（没有存活 fiber ⇒ 差异比较不成立，
//!   选项没变也重装一次）→ 等新实例收敛；结果记在 [`tree::ReloadOutcome`]，
//!   [`entry::Entry::current_factory`] 读回当前实例用的那个工厂。重装**不落 `unload` 日志**（句柄已摘，
//!   `tree::self_dispose` 第 3 条提前返回），这一条偏差写在 `docs/embedding-contract.md` 的 API-26。
//! - [`events`]（§7.2 / API-16）：`loader/*` 的 **5 个**事件描述符与发点（`loader/entry-init`、
//!   `loader/patch-context`、`loader/partial-dispose`、`loader/config-update`、`loader/volatile-update`；
//!   上游也只有这 5 个）；
//! - [`observer`]（API-16 / L11）：只读观察面 [`observer::EntryPhase`]（五态）与
//!   [`observer::EntrySnapshot`]（id / name / group / phase / error / source / fiber；`error` 不抹旧值
//!   直到成功、`source` 是源位置）；
//! - [`loader`]（API-15 / API-16）：Loader 服务与插件 —— [`loader::LoaderPlugin`]（`store` / `resolver` /
//!   `builtins`，配置 `{"base_url": "…"}` 解析成 [`loader::LoaderOptions`]）装上后提供 `loader` 服务
//!   （[`loader::LOADER_KEY`]），观察面 `snapshot / entry / locate / tasks / await_ready`，以及
//!   **await 拦截**（`inject: { loader: { await: true } }` → [`loader::LoaderIntercept`]：`tasks()` 非空时
//!   依赖方保持 `Pending`，`await_ready()` 等空后唤醒并收敛）；
//! - [`compose`]（API-27；L13 / AC-12 / AC-13）：库级组合导出 [`compose::compose_entry`]——吃一份根 entry
//!   的选项 + 注入的 file store + base，吐一张打平的 [`compose::Composition`]（前序 entry 清单、
//!   `config` 已叠完该 include 的 patch 层、`disabled` 沿父链算好、每行记 [`compose::EntryOrigin`]）。
//!   **不启动树**（只调 [`fs::FileStore::read`]、不建 Context、不调 [`resolve::PluginResolver`]）；
//!   解析 / 校验 / patch 层叠 / id 分配走 M2 已交付的同一批函数（读一份配置的外壳
//!   `include::parse_entry_file` 与 Include 读链共用）；`!!js` 按 [`yaml::YamlError`] 的
//!   `config.expression_unsupported` 报错带文件与 1 基行列，include 递归成环报
//!   [`cordis_core::ErrorCode::LoaderComposeCycle`]（`loader.compose_cycle`，M3 的加性码）；
//! - [`patch`]（API-23）：patch 组合算法唯一一份实现——[`patch::apply_patches`]（L13 的
//!   [`patch::apply_entry_patches`] 是它的再导出）、归属索引 [`patch::PatchIndex`] / [`patch::EntryOwner`]、
//!   [`patch::PatchResult`] 唯一产出、[`patch::ensure_ids`] / [`patch::ensure_insert_ids`] 与
//!   [`patch::route_journal`]；顺序敏感、边插入边索引、替换 group 的 config 前先 unmount（S-PATCH-01–04）。
//!
//! ## 定位与边界
//!
//! - **不直接碰文件系统**（不变式 6）：读整文件与写整文件都走注入的 [`fs::FileStore`]；默认实现是
//!   `cordis_runtime::StdFileStore`，测试用 [`fs::MemoryFileStore`]。本 crate 里不出现任何文件系统调用；
//!   解析与写回也只吃字符串与文件名。
//! - **模块解析也是注入接口**（L10 静态部分）：[`resolve::PluginResolver`]（`scope_of` / `resolve`）
//!   由宿主给，本模块提供静态注册表实现 [`resolve::StaticResolver`]（按项目 scope 缓存解析结果、
//!   失败不缓存）；`cordis:` 内置名是数据契约（[`resolve::Builtins`]，M2 预置 `cordis:group` /
//!   `cordis:include`），[`resolve::resolve_name`] 是「内置名 → 相对路径 → 宿主解析器」的优先级入口。
//!   找不到只有「这个 name 本身找不到」才是 [`resolve::ResolveError::ModuleNotFound`]（报在 entry 的
//!   `name` 位置）。
//! - **整数与浮点分开存**：`1` 与 `1.0` 不互变（设计 §6.7 / D-M2-19、账本 S21）。
//! - **不做表达式**（D9）：`!!js` 是认识的 tag，但这里直接拒绝并给位置，不求值、也不产出表达式节点；
//!   写回路径也没有产出表达式的路径。
//! - 写整文件带 `expected` 是「文件赢 + 冲突上报」的原子比较并写：不带预条件的写会静默覆盖外部编辑，
//!   冲突就观察不到（设计 §1.3.2）。
//! - **错误码**（设计 §7.3）：`cordis_core::ErrorCode` 的 loader 族五码已接上 —— entry 选项校验失败
//!   走 `loader.entry_invalid`（[`entry::EntryValidationError::to_cordis_error`]，带 issues 与路径 /
//!   位置）、`name` 解析不到走 `loader.module_not_found`（[`entry::Entry::last_error`]）、
//!   `!!js` / 解析失败走 `config.expression_unsupported` / `loader.config_file`
//!   （[`yaml::YamlError::error_code`]）；树操作错误经 `From<TreeError> for CordisError` 上抛。
//!   组合导出（M3）另加**一个**码：`loader.compose_cycle`（include 递归成环，[`compose::ComposeError`]）；
//!   既有的五个码与既有 `as_str()` 一个字不改。
//! - **更新判定 / volatile 提交 / 回写 / reload 日志**（§8.2、K11、L12）：更新判定与 volatile 提交
//!   在 [`entry::Entry::update`] / `entry::Entry::commit_volatile`；回写（`internal/commit`）与
//!   reload 日志（`internal/update`）是 [`loader`] 装上时注册的两组监听。值校验错误的源位置由
//!   [`entry::Entry::trace_validation`] 补（位置经 `EntryTree::set_entry_source` 接缝）。
//! - **`internal/plugin` 的 8 分支自 dispose 与 `unload` 日志**（§8.9 / D-M2-24 / L11）：树构造时注册
//!   的同一个监听里，Pending 视图合并 entry 的 `inject`、Disposed 视图做 **8 分支自 dispose 判定**
//!   （`crate::tree::register_entry_plugin_hook` / `crate::tree::self_dispose`：顺序即行为，任一命中
//!   即不写；全不命中才把 `entry.options.disabled` 写成 `true` 并 `commit` 一条 `EntryChange`）。
//!   `unload` 日志（`show_log`）打在第 5 条（树在销毁）之后、第 6 条之前，与 `apply` / `reload` 同一条件；
//! - **还没做的**：`Entry::get_location` 接 [`locate::Locator`]（源位置接缝
//!   `EntryTree::set_entry_source` 已接上「entry → 行位置」那一档，`get_location(path)` 的三支还没接）。

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links)]
// 本 crate 只做纯数据与注入接缝，不碰裸指针。
#![forbid(unsafe_code)]

pub mod compose;
pub mod emit;
pub mod entry;
pub mod events;
pub mod fs;
pub mod group;
pub mod include;
pub mod isolation;
pub mod loader;
pub mod locate;
pub mod observer;
pub mod patch;
pub mod resolve;
pub mod tree;
pub mod value;

mod util;
pub mod yaml;
