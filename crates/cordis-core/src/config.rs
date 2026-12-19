//! 插件配置（API-7）与类型擦除接缝 `ConfigOps`（D-M2-13）：schema + 校验 + 序列化往返 +
//! 回写形状 + volatile 引用枚举。
//!
//! 五个方法**都有默认实现**（D-M2-03）：M1 手写的 `validate / to_raw` 实现不用补新方法也能编。
//! `#[derive(Config)]`（M2 第二段，`cordis-core-macros`）生成 `schema` / `validate` / `to_raw` /
//! `volatile_refs`：`validate` = `schema::resolve` + serde 反序列化，`to_raw` = serde 序列化；
//! `simplify` 走本 trait 的默认实现（`schema::simplify(&Self::schema(), &self.to_raw())`）。
//!
//! 注意默认实现的失败路径（D-M2-03）：忘写 `schema` 的类型悄悄退化成 `Any`（差异比较退回全量
//! raw 比较、`simplify` 也只脱一层）；trait 没有 `DeserializeOwned` 约束，所以默认的 `validate`
//! 无法通用地构造 `Self`，只能返回「未实现」错误（不会静默通过）——真正的校验由
//! `#[derive(Config)]` 或手写实现提供。
//!
//! `ConfigOps` 是 fiber 与后续 loader 共用的类型擦除接缝（设计 §5.4）：`spawn_plugin` 时由
//! `P::Config` 构造一次，五操作对应 `Config` 的五个方法，调用方不再能直接摸到配置类型。

use std::any::Any;
use std::cell::OnceCell;
use std::fmt;
use std::rc::Rc;

use serde_json::Value;

use crate::schema::{
    self, resolve_detailed, ConfigPath, ResolveOptions, ResolvedConfig, SchemaNode,
    ValidationError, VolatileHandle,
};

/// 插件配置（API-7）：schema、校验、序列化往返、回写形状与 volatile 引用枚举。
///
/// 需要 `Clone`：同一 fiber 每次激活都要把配置交给 `Plugin::apply`（`restart()` / 依赖收敛会重跑）。
/// 需要 `Serialize / Deserialize` 的类型由用户自己 `#[derive]`（D-M2-02）；trait 本身不要求它们。
pub trait Config: Sized + Clone + 'static {
    /// 该配置的 schema（默认 `Any`：原样通过，没有默认值 / volatile 元数据）。
    ///
    /// 缺省是 `SchemaNode::any()`；忘写 schema 的类型会退化成 `Any`（差异比较退回全量 raw 比较）。
    fn schema() -> SchemaNode {
        SchemaNode::any()
    }

    /// 校验并归一化原始配置文本（默认实现返回「未实现」校验错误）。
    ///
    /// 默认实现无法通用地构造 `Self`（trait 没有 `Deserialize` 约束），因此它对没写
    /// `validate` 的类型**报错而不是静默通过**；`#[derive(Config)]` 会生成真正的实现，
    /// 手写实现也照旧提供它。
    ///
    /// # Errors
    ///
    /// 配置不合法时返回 [`ValidationError`]；调用方（`Fiber` 的激活 / 更新）把它转成
    /// `config.invalid`。
    fn validate(_raw: &Value) -> Result<Self, ValidationError> {
        Err(ValidationError::new(
            "Config::validate is not implemented for this type",
        ))
    }

    /// 把有效配置导出成可序列化形状（写 `Fiber::config_effective`；缺省 `Value::Null`）。
    fn to_raw(&self) -> Value {
        Value::Null
    }

    /// 回写形状（L12、S10）：等于默认的字段不落盘、volatile 字段落成快照值。
    ///
    /// 缺省 = `schema::simplify(&Self::schema(), &self.to_raw())`；`schema::simplify` 返回
    /// `None`（等于默认值）时本方法返回 `Value::Null`（API-7 的签名是 `Value`；
    /// 需要区分「不落盘」与「值就是 null」的调用方直接用 `schema::simplify` 的 `Option`）。
    fn simplify(&self) -> Value {
        schema::simplify(&Self::schema(), &self.to_raw()).unwrap_or(Value::Null)
    }

    /// volatile 引用枚举（K11）：`(路径, 类型擦除句柄)`；默认空（没有 volatile 引用的配置）。
    ///
    /// `#[derive(Config)]` 只在配置结构体含 `Volatile<T>` 字段时生成它；不含时走本默认实现（空列表）。
    /// 手写实现可以按自己的字段返回。
    fn volatile_refs(&self) -> Vec<(ConfigPath, VolatileHandle)> {
        Vec::new()
    }
}

/// 配置适配器（D-M2-13、设计 §5.4）：类型擦除的 schema 驱动操作接缝。
///
/// `spawn_plugin` 时由 `P::Config` 构造一次（[`ConfigOps::new`]），之后 fiber（`Fiber::config_ops`
/// 可读）与后续 loader 都只经它做 schema 驱动的操作；M1 的 `ConfigBuilder` / `ConfigExporter`
/// 两个散函数由它替代。五个操作对应 `Config` 的五个方法：
///
/// | 操作 | 语义 | 谁用 |
/// | --- | --- | --- |
/// | [`schema`](ConfigOps::schema) | 配置的 `SchemaNode`（首次访问时构造并缓存） | loader 的 diff / 回写 / 追溯 |
/// | [`resolve`](ConfigOps::resolve) | `raw` → 类型化配置 | fiber 激活与更新；loader 的纯候选解析 |
/// | [`export`](ConfigOps::export) | 类型化配置 → 可序列化形状（`to_raw`） | `config_effective`、回写 |
/// | [`simplify`](ConfigOps::simplify) | 类型化配置 → 回写形状 | L12 回写 |
/// | [`volatile_refs`](ConfigOps::volatile_refs) | 类型化配置 → volatile 引用枚举 | K11 引用提交、按路径比较 |
pub struct ConfigOps {
    schema_fn: fn() -> SchemaNode,
    schema: OnceCell<SchemaNode>,
    resolve_fn: ResolveOp,
    export_fn: ExportOp,
    simplify_fn: SimplifyOp,
    volatile_refs_fn: VolatileRefsOp,
}

/// 类型擦除后的类型化配置（`ConfigOps` 的操作入参 / 产出）。
pub type TypedConfig = Rc<dyn Any>;
/// `ConfigOps` 的解析结果（类型化配置或 `ValidationError`）。
pub type ResolveResult = Result<TypedConfig, ValidationError>;
/// `ConfigOps::resolve` 的函数指针形状（`raw` + 选项 → 类型化配置）。
type ResolveOp = fn(&Value, &ResolveOptions) -> ResolveResult;
/// `ConfigOps::export` 的函数指针形状（类型化配置 → `to_raw` 形状）。
type ExportOp = fn(&TypedConfig) -> Value;
/// `ConfigOps::simplify` 的函数指针形状（类型化配置 → 回写形状）。
type SimplifyOp = fn(&TypedConfig) -> Value;
/// `ConfigOps::volatile_refs` 的函数指针形状（类型化配置 → volatile 引用枚举）。
type VolatileRefsOp = fn(&TypedConfig) -> Vec<(ConfigPath, VolatileHandle)>;

impl fmt::Debug for ConfigOps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfigOps")
            .field("schema", self.schema())
            .finish_non_exhaustive()
    }
}

impl ConfigOps {
    /// 由配置类型构造适配器（`spawn_plugin` 调它）。
    ///
    /// schema 第一次经 [`ConfigOps::schema`] 读到时才构造并缓存（`OnceCell`）。
    pub fn new<C: Config>() -> Rc<ConfigOps> {
        Rc::new(ConfigOps {
            schema_fn: C::schema,
            schema: OnceCell::new(),
            resolve_fn: resolve_typed::<C>,
            export_fn: export_typed::<C>,
            simplify_fn: simplify_typed::<C>,
            volatile_refs_fn: volatile_refs_typed::<C>,
        })
    }

    /// 配置的 `SchemaNode`（首次访问时构造并缓存）。
    pub fn schema(&self) -> &SchemaNode {
        self.schema.get_or_init(self.schema_fn)
    }

    /// `raw` → 类型化配置（`C::validate`）。
    ///
    /// `C::validate` 的签名不带选项（D-M2-03），所以 `options` 只经
    /// [`ConfigOps::resolve_resolved`] 进 schema 侧的普通值指纹；这里按 `C::validate` 的
    /// 默认口径解析。
    ///
    /// # Errors
    ///
    /// `C::validate` 拒绝这份配置时返回 [`ValidationError`]。
    pub fn resolve(
        &self,
        raw: &Value,
        options: &ResolveOptions,
    ) -> Result<Rc<dyn Any>, ValidationError> {
        (self.resolve_fn)(raw, options)
    }

    /// 类型化配置 → 可序列化形状（`C::to_raw`）；类型对不上（不是本适配器的配置类型）回 `Value::Null`。
    pub fn export(&self, typed: &Rc<dyn Any>) -> Value {
        (self.export_fn)(typed)
    }

    /// 类型化配置 → 回写形状（`C::simplify`，L12）；类型对不上回 `Value::Null`。
    pub fn simplify(&self, typed: &Rc<dyn Any>) -> Value {
        (self.simplify_fn)(typed)
    }

    /// 类型化配置 → volatile 引用枚举（`C::volatile_refs`，K11）；类型对不上回空列表。
    pub fn volatile_refs(&self, typed: &Rc<dyn Any>) -> Vec<(ConfigPath, VolatileHandle)> {
        (self.volatile_refs_fn)(typed)
    }

    /// 从原始配置解析出一份 [`ResolvedConfig`]：类型化配置 + 普通值指纹（`resolve_detailed`，
    /// volatile 路径是固定哨兵）+ volatile 引用 + 有效值原文（`export`）。
    ///
    /// # Errors
    ///
    /// `C::validate` 或按 schema 解析失败时返回 [`ValidationError`]。
    pub(crate) fn resolve_resolved(
        &self,
        raw: &Value,
        options: &ResolveOptions,
    ) -> Result<ResolvedConfig, ValidationError> {
        let typed = self.resolve(raw, options)?;
        let detailed = resolve_detailed(self.schema(), raw, options)?;
        let effective_raw = self.export(&typed);
        let refs = self.volatile_refs(&typed);
        Ok(ResolvedConfig::new(
            typed,
            detailed.ordinary,
            refs,
            effective_raw,
        ))
    }

    /// 从已有的类型化配置建 [`ResolvedConfig`]（`ctx.plugin` 直接给的类型化配置这一路：
    /// 没有 raw 输入可解析，有效值原文走 `export`，普通值指纹按 `schema` 从有效值原文重算，
    /// 算不出就退回原值）。
    pub(crate) fn resolved_from_typed(&self, typed: Rc<dyn Any>) -> ResolvedConfig {
        let effective_raw = self.export(&typed);
        let ordinary = resolve_detailed(self.schema(), &effective_raw, &ResolveOptions::default())
            .map_or_else(|_| effective_raw.clone(), |detailed| detailed.ordinary);
        let refs = self.volatile_refs(&typed);
        ResolvedConfig::new(typed, ordinary, refs, effective_raw)
    }
}

fn resolve_typed<C: Config>(
    raw: &Value,
    _options: &ResolveOptions,
) -> Result<Rc<dyn Any>, ValidationError> {
    let typed = C::validate(raw)?;
    Ok(Rc::new(typed))
}

fn export_typed<C: Config>(typed: &Rc<dyn Any>) -> Value {
    typed.downcast_ref::<C>().map_or(Value::Null, C::to_raw)
}

fn simplify_typed<C: Config>(typed: &Rc<dyn Any>) -> Value {
    typed.downcast_ref::<C>().map_or(Value::Null, C::simplify)
}

fn volatile_refs_typed<C: Config>(typed: &Rc<dyn Any>) -> Vec<(ConfigPath, VolatileHandle)> {
    typed
        .downcast_ref::<C>()
        .map(C::volatile_refs)
        .unwrap_or_default()
}

/// 从原始配置解析出一份 `ResolvedConfig`（纯函数：不发布、不改任何字段）。
///
/// 放在 `config` 侧而不是 `schema/resolved.rs`：`schema` 模块不反向依赖 `Config` trait（单层依赖）。
impl ResolvedConfig {
    /// 走 `C::validate` → `C::to_raw` → `C::volatile_refs`，并按 `C::schema` 算普通值指纹。
    ///
    /// # Errors
    ///
    /// `C::validate` 或按 schema 解析失败时返回 `ValidationError`。
    pub fn from_raw<C: Config>(raw: &Value) -> Result<ResolvedConfig, ValidationError> {
        ConfigOps::new::<C>().resolve_resolved(raw, &ResolveOptions::default())
    }
}

/// 无结构配置：原文照收（`ctx.inject` 的匿名插件用它）。
impl Config for Value {
    fn schema() -> SchemaNode {
        SchemaNode::any()
    }

    fn validate(raw: &Value) -> Result<Self, ValidationError> {
        Ok(raw.clone())
    }

    fn to_raw(&self) -> Value {
        self.clone()
    }
}
