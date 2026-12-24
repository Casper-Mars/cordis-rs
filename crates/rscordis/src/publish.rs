//! `pack` / `publish`（M5 方案 §8.8）：把清单嵌进组件产出单个 `.wasm`；`wkg oci push` 推组件并
//! 打印可直接贴进索引的条目。
//!
//! ## `pack <dir> -o <file>`（§8.8 ①–⑦ 逐条落地）
//!
//! | 步 | 做什么 | 在这里 |
//! | --- | --- | --- |
//! | ① | 读 `<dir>/manifest.yaml` + `entry` 指的组件（与目录安装**同一份**读取规则：`read_local_package`） | `pack_dir` |
//! | ② | 算**载荷摘要**（目录形态没有清单段，等价于 `sha256(组件)`） | `pack_dir` |
//! | ③ | 清单缺 `digest` → 把算出来的值写进**包内**清单（源目录 `manifest.yaml` 不改）；清单有但与载荷不符 → `plugin.digest_mismatch`（4） | `manifest_with_digest` / `read_local_package` |
//! | ④ | `WasmResolver::load(<暂存目录>)` 做静态校验（打包前就拦住坏包） | `lifecycle::add::static_check` |
//! | ⑤ | `wasm-encoder` 在组件**末尾纯追加** `cordis.manifest` 段（payload = 包内清单字节），前面字节一个不动 | `cordis_plugin_store::embed_manifest` |
//! | ⑥ | 写 `-o` 指定的单个 `.wasm`（原子写：同目录临时文件 → `fsync` → `rename`） | `pack_dir` |
//! | ⑦ | 输出 `path` / `size` / 载荷摘要 / `manifest{name,version,digest}`（`--json` 的 `data` 同形状） | `run_pack` |
//!
//! **两次 pack 逐字节一致**：读盘只读源目录 → 清单文本只做「原文」或「原文 + 一行 `digest`」两种确定
//! 变换 → `embed_manifest` 无随机、无重编码 → `write_atomic` 只写这一份字节。整条链上没有时间戳、
//! 没有临时路径进字节。
//!
//! ## `publish <dir|file> --ref <ref>`（§8.8）
//!
//! ① 目录 → 先 `pack` 到临时文件（`<home>/.tmp/publish/out/package.wasm`）；② `wkg oci push <ref> <file>`
//! （T2 的 [`crate::tools::Transport`] / `WkgTransport`，不另写调用；推之前先跑 `wkg --version`）；
//! ③ 输出 `ref`、载荷摘要、**工具报的 manifest digest**（`wkg oci push` 打的那行 `digest: sha256:…`
//! 是 artifact digest，**不是**载荷摘要——两个字段分开给：`digest` / `payload_digest`）、以及一段
//! **可直接贴进索引的 JSON**（`index_entry`）；④ **索引登记是发布者的事**：本命令只打印条目，不替
//! 发布者上传 / 改写任何 `index.json`。
//!
//! **没有 `--sign`**：签名本期不做（§8.8 / 需求方决定）。
//!
//! **失败转译**按 §7.3：`wkg` 缺失 → `plugin.tool_missing`（5）；版本不在支持的线 → `plugin.tool_version`（5）；
//! `oci push` 非 0 / 超时 → `plugin.tool_failed`（5）；`--offline` 下要网络 → `plugin.source_unreachable`
//! （5，不调 `wkg`）。**凭证**由 `wkg` 自己读它的配置，本仓库不读、不存、不打印。
//!
//! ## 两条命令都要 home 的原因（读了什么、写了什么）
//!
//! `pack` 的静态校验要 `<home>/host.yaml` 的 `wasm` 限额与 `WasmHost` 接线（与 `add` 同一份
//! `crate::host::build_wasm_stack`），暂存走 `<home>/.tmp/<op>/`，写的时候持 `<home>/.lock`
//! （§7.6）。所以两条命令都要**可解析的 home**（`--home` > `CORDIS_HOME` > `$HOME/.cordis`），
//! 并且**会写**这三样东西：`<home>/` 与 `<home>/.tmp/<op>/`（建目录）、`<home>/.lock`（排他锁 +
//! 把本进程 pid 写进去）——同一 home 上再跑一条写命令会撞锁 → `plugin.state_conflict`（退出 7）；
//! 暂存目录退出即删，`.lock` 文件留着（同 `add` / `remove` 等写命令一样）。
//!
//! **不写**的是 home 里的**状态文件**：`cordis.lock`（安装记录）、`plugins.yaml`（托管 entry 树）、
//! `plugins/`（store）、`cordis.yaml`（用户树）、`index-sources.yaml`、`cache/` —— 发布侧一个字节
//! 都不改它们（`host.yaml` 也只读），发布不改变任何已装插件 / 条目 / 索引。

use std::fs;
use std::path::{Component, Path, PathBuf};

use cordis_loader::emit::{stringify, AliasPolicy, StringifyOptions};
use cordis_loader::value::ConfigValue;
use cordis_loader::yaml::parse_entry_yaml;
use cordis_plugin_store::package::Package;
use cordis_plugin_store::{embed_manifest, write_atomic, Home};
use cordis_wasm::{Manifest, MANIFEST_FILE};
use serde_json::{json, Value};

use crate::cli::{GlobalFlags, PackArgs, PublishArgs};
use crate::commands::{entry_of, CommandId};
use crate::error::{self, CliError};
use crate::lifecycle::add::{normalize_entry, read_local_package, static_check};
use crate::lifecycle::{acquire_lock, now_rfc3339, package_invalid, with_warnings, Printer, TmpOp};
use crate::resolve::HostSettings;
use crate::tools::{translate_tool_error, ToolLocator, ToolOperation, Transport, WkgTransport};

/// `pack` 的正确用法一行（`plugin.usage` 的消息里带它）。
pub fn pack_usage() -> &'static str {
    entry_of(CommandId::Pack).usage
}

/// `publish` 的正确用法一行（`plugin.usage` 的消息里带它）。
pub fn publish_usage() -> &'static str {
    entry_of(CommandId::Publish).usage
}

/// 一次打包的结论（`pack` 与 `publish` 的目录分支共用同一份）。
#[derive(Debug, Clone)]
struct Packed {
    /// 产出的单个 `.wasm` 文件路径。
    path: PathBuf,
    /// 产出文件的大小（字节）。
    size: usize,
    /// **载荷**摘要（`sha256:` + 64 位小写 hex）：去掉 `cordis.manifest` 段后其余字节的 sha256。
    payload_digest: String,
    /// 清单 `name`。
    name: String,
    /// 清单 `version`。
    version: String,
}

/// 跑 `plugin pack <dir> -o <file>`（§8.8 ①–⑦）：成功退出 0。
///
/// 两处 `-o` 的用法守卫，命中都是 `plugin.usage`（退出 2，带正确用法一行）：
///
/// - `-o` 指到已存在的目录 —— `pack` 的产物永远是**一个文件**；
/// - `-o` 落在**源目录**里（例如 `-o <dir>/<entry>`）—— 那会覆盖源组件：写完之后这个目录再 pack 会因
///   「组件已有 `cordis.manifest` 段」被拒（退出 4），先把话讲清楚。比较前两边都按当前目录做词法
///   归一（不解析符号链接），所以 `./hello` 与 `/abs/hello`、`hello/../hello/x.wasm` 都算得出来。
pub fn run_pack(global: &GlobalFlags, args: &PackArgs) -> Result<u8, CliError> {
    let printer = Printer::new(global, CommandId::Pack);
    let home = Home::discover(global.home.as_deref())?;
    let settings = HostSettings::load(&home)?;
    let source_dir = absolute_lexical(&args.dir)?;
    let output = absolute_lexical(&args.output)?;
    if output.starts_with(&source_dir) {
        return Err(error::usage_error(
            pack_usage(),
            format!(
                "-o {} is inside the plugin directory {}; write the package outside it (packing into the source directory would overwrite the component it packs)",
                args.output.display(),
                args.dir.display()
            ),
        ));
    }
    if args.output.is_dir() {
        return Err(error::usage_error(
            pack_usage(),
            format!(
                "-o {} is a directory; pass the output .wasm file path",
                args.output.display()
            ),
        ));
    }
    // 暂存落在 <home>/.tmp/pack/、写的时候持 <home>/.lock（§7.6）。
    let _guard = acquire_lock(&home)?;
    let packed = pack_dir(&args.dir, &args.output, &home, &settings)?;

    let data = json!({
        "path": packed.path.display().to_string(),
        "size": packed.size,
        "payload_digest": packed.payload_digest,
        "manifest": {
            "name": packed.name,
            "version": packed.version,
            "digest": packed.payload_digest,
        },
    });
    let human = vec![
        format!(
            "packed {}@{} -> {}",
            packed.name,
            packed.version,
            packed.path.display()
        ),
        format!("  size:           {} bytes", packed.size),
        format!("  payload digest: {}", packed.payload_digest),
        format!(
            "  manifest:       name={} version={} digest={}",
            packed.name, packed.version, packed.payload_digest
        ),
    ];
    printer.success(data, &human);
    Ok(0)
}

/// 跑 `plugin publish <dir|file> --ref <ref>`（§8.8）：成功退出 0。
///
/// 只打印索引条目，**不上传索引**（登记是发布者的事）。
pub fn run_publish(global: &GlobalFlags, args: &PublishArgs) -> Result<u8, CliError> {
    let printer = Printer::new(global, CommandId::Publish);
    let reference = args.reference.trim();
    if reference.is_empty() {
        return Err(error::usage_error(
            publish_usage(),
            "`--ref` must not be empty",
        ));
    }
    // `--offline` 下要网络的命令立刻失败（§8.10 最后一行）：不调 `wkg`、不建 home、不建暂存。
    if global.offline {
        return Err(error::source_blocked_by_offline(reference));
    }
    let home = Home::discover(global.home.as_deref())?;
    let settings = HostSettings::load(&home)?;
    let _guard = acquire_lock(&home)?;
    let tmp = TmpOp::fresh(&home, "publish")?;

    // ① 目录 → 先 pack 到临时文件（`out/` 子目录：`pack` 的产物不落在收包暂存目录里，免得与清单
    //    `entry` 同名时互相覆盖）；单文件 → 直接用。
    let input = Path::new(args.path.as_str());
    let input_label = input.display().to_string();
    let metadata = fs::metadata(input).map_err(|error| {
        package_invalid(&input_label, format!("cannot read the source: {error}"))
    })?;
    let component_file = if metadata.is_dir() {
        let packed = tmp.path().join("out").join("package.wasm");
        pack_dir(input, &packed, &home, &settings)?;
        packed
    } else if metadata.is_file() {
        input.to_path_buf()
    } else {
        return Err(package_invalid(
            &input_label,
            "publish expects a plugin directory or a .wasm package",
        ));
    };

    // ② 收包校验（与 `add` 的单文件分支同一份 `read_local_package`：`cordis.manifest` 段恰好一个、
    //    清单必须声明 `digest`、载荷摘要相等）。清单给索引条目提供 name / version / api / capabilities。
    let stage = tmp.path().join("stage");
    fs::create_dir_all(&stage)
        .map_err(|error| error::internal(format!("cannot create {}: {error}", stage.display())))?;
    let package = read_local_package(
        &component_file,
        &stage,
        &component_file.display().to_string(),
    )?;

    // ③′ 只提示不拦：`--ref` 末段的仓库名 / tag 与清单 `name` / `version` 不一致时打 warning
    //    （**不改退出码**，也不阻止推送：装的时候认的是包内清单，不是 ref 的 tag）。`--json` 进
    //    `data.warnings`，人读写 stderr。
    let warnings = ref_warnings(reference, &package.manifest.name, &package.version);
    if !printer.is_json() {
        for warning in &warnings {
            eprintln!("warning: {warning}");
        }
    }

    // ③ 推：`wkg oci push <ref> <file.wasm>`（T2 的 `Transport::push`，不另写调用）；推之前跑一次
    //    `wkg --version`（不在支持的版本线 → `plugin.tool_version`，退出 5）。
    let locator = ToolLocator::from_env();
    let transport = WkgTransport::discover(&locator)
        .map_err(|error| translate_tool_error(ToolOperation::Push, Some(reference), &error))?;
    transport
        .version()
        .map_err(|error| translate_tool_error(ToolOperation::VersionCheck, None, &error))?;
    let pushed = transport
        .push(reference, &component_file)
        .map_err(|error| translate_tool_error(ToolOperation::Push, Some(reference), &error))?;

    // ④ 输出：`ref` / 载荷摘要 / 工具报的 manifest digest（artifact digest，与载荷摘要不是一回事）/
    //    可直接贴进索引的 JSON（§6.4 的 `plugins[]` 一条）。
    let index_entry = index_entry(&package, &pushed.reference);
    let index_json = serde_json::to_string_pretty(&index_entry).unwrap_or_else(|_| "{}".to_owned());
    let data = with_warnings(
        json!({
            "ref": pushed.reference,
            "digest": pushed.digest,
            "payload_digest": package.digest,
            "index_entry": index_entry,
        }),
        &warnings,
    );
    let human = vec![
        format!("pushed {}", pushed.reference),
        format!("  payload digest:  {}", package.digest),
        format!(
            "  artifact digest: {}",
            pushed
                .digest
                .as_deref()
                .unwrap_or("(not reported by the tool)")
        ),
        "  index entry (paste it into the `plugins` array of your own index.json):".to_owned(),
        index_json,
        "  note: registering the plugin in an index is the publisher's job; this command only prints the entry"
            .to_owned(),
    ];
    printer.success(data, &human);
    Ok(0)
}

/// 把路径按当前目录规范成绝对路径（**词法**归一：去掉 `.`、消掉 `..`，不解析符号链接、不要求存在）。
///
/// 与 `cordis-plugin-store` 的 `Home` 归一同一套口径：用来比「`-o` 是不是落在源目录里」，所以
/// `-o` 还没写出来（文件不存在）也判得出来。
fn absolute_lexical(path: &Path) -> Result<PathBuf, CliError> {
    let cwd = std::env::current_dir().map_err(|error| {
        error::internal(format!("cannot determine the current directory: {error}"))
    })?;
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let mut normalized = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    Ok(normalized)
}

/// 打包一个插件目录（`pack` 与 `publish` 的目录分支共用）：产出单个 `.wasm` 写到 `output`。
///
/// 步骤与 `run_pack` 头上的 ①–⑥ 一一对应；返回拿到的四样东西供输出用。
fn pack_dir(
    dir: &Path,
    output: &Path,
    home: &Home,
    settings: &HostSettings,
) -> Result<Packed, CliError> {
    let dir_label = dir.display().to_string();
    let metadata = fs::metadata(dir).map_err(|error| {
        package_invalid(
            &dir_label,
            format!("cannot read the plugin directory: {error}"),
        )
    })?;
    if !metadata.is_dir() {
        return Err(package_invalid(
            &dir_label,
            "pack expects a plugin directory (manifest.yaml + the component its `entry:` points at)",
        ));
    }

    // ① 读目录：与目录安装同一份读取规则（manifest.yaml + `entry` 组件、M4 的清单校验、载荷摘要；
    //    清单已经声明 `digest` 就当场比，不符 → `plugin.digest_mismatch`，退出 4）。
    let staging = TmpOp::fresh(home, "pack")?;
    let package = read_local_package(dir, staging.path(), &dir_label)?;
    let payload_digest = package.digest.clone();

    // ② 包内清单：清单缺 `digest` → 把算出来的载荷摘要写进**包内**清单（源目录的 manifest.yaml 不改）。
    let manifest_path = staging.path().join(MANIFEST_FILE);
    let manifest_text = fs::read_to_string(&manifest_path).map_err(|error| {
        error::internal(format!("cannot read {}: {error}", manifest_path.display()))
    })?;
    let embedded_manifest = if package.manifest.digest.is_some() {
        manifest_text
    } else {
        manifest_with_digest(&manifest_text, &payload_digest, &dir_label)?
    };

    // ③ 静态校验：`WasmResolver::load(<暂存目录>)`（编译 + api / 事件表 / 接口 / 能力），打包前拦住坏包。
    static_check(home, settings, staging.path())?;

    // ④ embed：在组件**末尾纯追加** `cordis.manifest` 段（payload = 包内清单字节），前面字节一个不动。
    let component_path = staging
        .path()
        .join(normalize_entry(&package.manifest.entry));
    let component = fs::read(&component_path).map_err(|error| {
        error::internal(format!("cannot read {}: {error}", component_path.display()))
    })?;
    let output_label = output.display().to_string();
    let bytes = embed_manifest(&component, embedded_manifest.as_bytes(), &output_label)?;

    // ⑤ 自校验：同一份字节按「读包」规则算回来，载荷摘要必须还是那个值（嵌入是纯追加 ⇒ 摘要不变）。
    let readback = Package::read(bytes.clone(), &output_label)?;
    if readback.digest() != payload_digest {
        return Err(error::internal(format!(
            "{}: the packaged component has payload digest {} but the source component had {payload_digest}; embedding the manifest must be append-only",
            output.display(),
            readback.digest()
        )));
    }

    // ⑥ 原子写（同目录临时文件 → fsync → rename；父目录缺就建）。
    write_atomic(output, &bytes)?;
    Ok(Packed {
        path: output.to_path_buf(),
        size: bytes.len(),
        payload_digest,
        name: package.manifest.name,
        version: package.version,
    })
}

/// 把载荷摘要写进**包内**清单文本（源目录的 `manifest.yaml` 不改）。
///
/// 常规路径是**追加一行** `digest: <载荷摘要>`：源清单刚被 M4 的解析器校验过，是合法的 YAML 映射，
/// 追加一个顶层键仍是一份合法清单。追加之后**回读校验**一次（解析得回来、且 `digest` 就是它）；
/// 不成立（例如源清单以文档结束标记收尾）就退回「解析成值 → 插 `digest` → 用 loader 的 emitter
/// 整份重写」——与 `cordis.lock` / `plugins.yaml` 同一份序列化（D-M2-19）。
fn manifest_with_digest(text: &str, digest: &str, label: &str) -> Result<String, CliError> {
    let mut appended = text.to_owned();
    if !appended.ends_with('\n') {
        appended.push('\n');
    }
    appended.push_str(&format!("digest: {digest}\n"));
    if declares_digest(&appended, digest, label) {
        return Ok(appended);
    }
    let document = parse_entry_yaml(label, text).map_err(|error| {
        CliError::new(
            "wasm.manifest",
            format!("{label}: invalid yaml: {}", error.message()),
        )
    })?;
    let Some(document) = document else {
        return Err(CliError::new(
            "wasm.manifest",
            format!("{label}: manifest is empty"),
        ));
    };
    let ConfigValue::Object(object) = document.into_value() else {
        return Err(CliError::new(
            "wasm.manifest",
            format!("{label}: manifest must be a mapping"),
        ));
    };
    // `ConfigObject` 在 `Rc` 里（`ConfigValue::Object`）：拷一份再插，不动源值。
    let mut object = (*object).clone();
    object.insert("digest", ConfigValue::str(digest));
    let rendered = stringify(
        &ConfigValue::Object(object.into()),
        &StringifyOptions::default(),
        AliasPolicy::Expand,
    );
    if !declares_digest(&rendered, digest, label) {
        return Err(error::internal(format!(
            "{label}: cannot write `digest` into the manifest that goes into the package"
        )));
    }
    Ok(rendered)
}

/// 回读校验：这段清单文本解析得回来，且 `digest` 就是给的那个值。
fn declares_digest(text: &str, digest: &str, label: &str) -> bool {
    Manifest::parse(text, label)
        .map(|manifest| manifest.digest.as_deref() == Some(digest))
        .unwrap_or(false)
}

/// `--ref` 与包内清单的一致性**提示**（只提示、不拦，退出码不变）。
///
/// ref 的末段 `<repo>[:<tag>][@<digest>]`：`<repo> ≠ 清单 name` 给一条，`<tag>` 存在且 `≠ 清单 version`
/// 再给一条；按 `@sha256:…` 固定的 ref 没有 tag，跳过 tag 那条。为什么只提示：装的时候认的是**包内
/// 清单**（名 / 版本 / 摘要）与锁里记的 `source.ref`，ref 的 tag 只是定位用的（§5.7 / §6.4 的
/// 「索引与 ref 只定位，不参与安全判定」），所以不拿它当判据——但名 / 版本对不上通常是发布者写错了
/// 命令，说一句比静默推上去有用。
fn ref_warnings(reference: &str, name: &str, version: &str) -> Vec<String> {
    let tail = reference.rsplit('/').next().unwrap_or(reference);
    let before_digest = match tail.split_once('@') {
        Some((before, _digest)) => before,
        None => tail,
    };
    let (repo, tag) = match before_digest.split_once(':') {
        Some((repo, tag)) => (repo, Some(tag)),
        None => (before_digest, None),
    };
    let mut warnings = Vec::new();
    if repo != name {
        warnings.push(format!(
            "`--ref {reference}`: the repository name `{repo}` does not match the manifest name `{name}`; pushing anyway (an installer takes the name from the manifest, not from the ref)"
        ));
    }
    if let Some(tag) = tag {
        if tag != version {
            warnings.push(format!(
                "`--ref {reference}`: the tag `{tag}` does not match the manifest version `{version}`; pushing anyway (an installer records the manifest version, not the tag)"
            ));
        }
    }
    warnings
}

/// `index_entry`：可直接贴进 `index.json`（§6.4 的 `plugins[]`）的一条。
///
/// 形状 = `{ name, versions: [{ version, source, digest, api, capabilities, published_at }] }`；
/// `digest` 与清单同口径（**载荷**摘要，不是 artifact digest）；`description` 是可选字段，清单里没有
/// 这个字段，所以不给。
fn index_entry(package: &crate::lifecycle::add::LocalPackage, reference: &str) -> Value {
    json!({
        "name": package.manifest.name,
        "versions": [{
            "version": package.version,
            "source": reference,
            "digest": package.digest,
            "api": package.manifest.api_range,
            "capabilities": package.capability_words(),
            "published_at": now_rfc3339(),
        }],
    })
}
