//! Cordis 配置派生宏：`#[derive(Config)]` 生成 `impl Schema` 与 `impl Config`（API-18）。
//!
//! 这个 crate 只做编译期的事：**不依赖 `cordis-core`**（生成代码写 `::cordis_core::…` 路径，
//! 与 serde derive 同形），所以 `core → core-macros` 不成环；运行时依赖只有 `syn` / `quote` /
//! `proc-macro2`。用户在 `cordis_core::Config` 或 `cordis_core::schema::Config` 两个路径都能用到
//! 本宏（core 的 crate 根与 `schema` 模块各有一处 re-export）。
//!
//! # 支持的形状
//!
//! 具名字段结构体（`struct S { … }`）；元组结构体、单元结构体、枚举、union 与带泛型参数的
//! 配置结构体在编译期报错（`schema` 数据要能静态描述形状）。
//!
//! 字段类型映射（`SchemaNode`）：
//!
//! | 字段类型 | schema |
//! |---|---|
//! | `String` / `str` | `schema::SchemaNode::string()` |
//! | `bool` | `SchemaNode::boolean()` |
//! | 整数 / 浮点（`i8`…`usize` / `f32` / `f64`） | `SchemaNode::number()` |
//! | `serde_json::Value` | `SchemaNode::any()` |
//! | `Option<T>` | `T` 的 schema（空值原样传过，Rust 侧变成 `None`） |
//! | `Vec<T>` | `SchemaNode::array(T 的 schema)` |
//! | `HashMap<K, V>` / `BTreeMap<K, V>` | `SchemaNode::dict(V 的 schema, K 的 schema)` |
//! | `Volatile<T>` | `T` 的 schema + `.volatile()`（并生成 `volatile_refs()` 枚举） |
//! | 其它类型 | `<T as cordis_core::schema::Schema>::schema()`（嵌套结构体 `#[derive(Config)]`，或手写 `impl Schema`） |
//!
//! # 字段属性 `#[config(...)]`
//!
//! | 写法 | 效果（`SchemaMeta`） |
//! |---|---|
//! | `#[config(default = <expr>)]` | `default_value(expr)`；`expr` 是 `serde_json::Value`（如 `json!({"a": 1})`） |
//! | `#[config(default)]` | `default_value` 取字段类型的 `Default`（转成 JSON 值） |
//! | `#[config(required)]` | `required()`：空输入先于默认值报 `missing required value` |
//! | `#[config(loose)]` | `loose()`：解析失败时返回默认值而不抛（S3） |
//! | `#[config(volatile)]` | 校验字段类型是 `Volatile<T>`（`Volatile<T>` 字段不写也自动按 volatile 处理） |
//! | `#[config(min = <num>, max = <num>, step = <num>)]` | `min()` / `max()` / `step()` |
//! | `#[config(pattern = "<regex>")]` | `pattern()`（**只落元数据，不执行**：core 的依赖边界里没有正则引擎，账本 S23） |
//! | `#[config(description = "…", link = "…", comment = "…", role = "…")]` | 文档 / 渲染元数据 |
//! | `#[config(hidden, deprecated, experimental)]` | 对应布尔元数据 |
//! | `#[config(lazy)]` | 字段 schema 包成 `SchemaNode::lazy`（递归结构体用；S12） |
//!
//! `#[serde(flatten)]` 的字段不进 schema 的声明字段表（未知键由非 strict object 原样并回，serde 把它
//! 收进 flatten 字段）；它不能与 `Volatile<T>` 字段出现在同一个结构体里（编译期报错）。
//!
//! # 生成的 `impl Config`
//!
//! - `schema()` = `<Self as Schema>::schema()`；
//! - `validate(raw)`：先走 `schema::resolve`（默认值 / 校验 / 未知字段并回），再用 serde 装进
//!   配置类型（没有 `Volatile<T>` 字段的配置整结构体反序列化；有 `Volatile<T>` 字段的配置按字段
//!   反序列化，`Volatile<T>` 字段走 `Volatile::from_value` 造引用）；
//! - `to_raw()`：serde 序列化回 `Value`（volatile 字段落成快照内容值）；
//! - `volatile_refs()`：只在有 `Volatile<T>` 字段时生成（路径 + 类型擦除句柄）；`simplify()` 走
//!   `Config` trait 的默认实现（`schema::simplify(schema, to_raw)`）。
//!
//! # 限制
//!
//! - 含 `Volatile<T>` 字段的配置结构体不要同时 `#[derive(Serialize, Deserialize)]`（`Volatile<T>`
//!   在类型层不可序列化，重复包装写不出，S11）；derive 的 `validate` / `to_raw` 也不要求整结构体
//!   实现 serde。这类结构体的字段按 Rust 字段名进出，也不支持 `#[serde(flatten)]`。
//! - **`#[serde(rename …)]` / `#[serde(rename_all …)]` 编译期拒绝**：schema 的键名永远是 Rust
//!   字段名（resolve 产出的键也是它）；改名会让 serde 期望的键名与 schema 不一致（validate 报
//!   `missing field`）。要改名请去掉 rename，或手写 `impl Schema` / `impl Config`。
//!   `#[serde(flatten)]` 则允许（且只有整结构体 serde 路径支持）。
//! - 嵌套结构体里的 `Volatile<T>` 目前不支持（编译期报错）：外层没有 `Volatile<T>` 字段时整结构体
//!   走 serde，而含 `Volatile<T>` 的内层结构体无法 derive `Deserialize` / `Serialize`（S11 的类型层
//!   约束使然）；volatile 字段要放在配置文件结构体的直接字段上（固定对象路径，S11）。
//! - 不带 `Volatile<T>` 字段的配置结构体按 serde 走整结构体转换：派生时请自己
//!   `#[derive(Serialize, Deserialize)]`（D-M2-02）。

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![forbid(unsafe_code)]

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::quote;
use syn::{
    parse_macro_input, spanned::Spanned, Attribute, Data, DeriveInput, Expr, Field, Fields,
    GenericArgument, Lit, LitStr, PathArguments, Token, Type,
};

/// `#[derive(Config)]`：生成 `impl Schema` 与 `impl Config`（API-18）。
///
/// 属性与形状见 crate 文档；用法：
///
/// ```ignore
/// use cordis_core::Config;
/// use serde_json::json;
///
/// #[derive(Clone, serde::Serialize, serde::Deserialize, Config)]
/// struct Demo {
///     #[config(default = json!("hello"))]
///     title: String,
///     #[config(required, min = 0)]
///     count: u32,
/// }
/// ```
#[proc_macro_derive(Config, attributes(config))]
pub fn derive_config(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand(input) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

/// 一个字段的元数据（`#[config(...)]` 与类型形状的解析结果）。
struct FieldSpec {
    ident: syn::Ident,
    ty: Type,
    name: String,
    volatile_inner: Option<Type>,
    flatten: bool,
    lazy: bool,
    default: Option<DefaultValue>,
    required: bool,
    loose: bool,
    min: Option<f64>,
    max: Option<f64>,
    step: Option<f64>,
    pattern: Option<String>,
    description: Option<String>,
    link: Option<String>,
    comment: Option<String>,
    role: Option<String>,
    hidden: bool,
    deprecated: bool,
    experimental: bool,
}

/// `#[config(default = …)]` 的两种写法。
enum DefaultValue {
    Expr(Expr),
    TypeDefault,
}

fn expand(input: DeriveInput) -> syn::Result<TokenStream2> {
    let ident = &input.ident;
    if !input.generics.params.is_empty() || input.generics.where_clause.is_some() {
        return Err(syn::Error::new(
            input.generics.span(),
            "#[derive(Config)] 不支持带泛型参数的配置结构体：schema 要在编译期给出确定的形状",
        ));
    }
    let named = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(named) => named,
            Fields::Unnamed(_) => {
                return Err(syn::Error::new(
                    ident.span(),
                    "#[derive(Config)] 只支持具名字段结构体（`struct S { field: T }`）",
                ))
            }
            Fields::Unit => {
                return Err(syn::Error::new(
                    ident.span(),
                    "#[derive(Config)] 只支持具名字段结构体（`struct S { field: T }`）",
                ))
            }
        },
        Data::Enum(_) => {
            return Err(syn::Error::new(
                ident.span(),
                "#[derive(Config)] 不支持枚举：配置结构体要能列出全部字段",
            ))
        }
        Data::Union(_) => {
            return Err(syn::Error::new(
                ident.span(),
                "#[derive(Config)] 不支持 union",
            ))
        }
    };
    // 形状检查之后再查 serde 改名：枚举 / 元组结构体带 rename_all 时报的是「不支持的形状」，
    // 而不是被 rename 报错掩盖真实原因。
    reject_serde_rename(&input.attrs)?;

    let mut specs = Vec::new();
    for field in &named.named {
        specs.push(parse_field(field)?);
    }
    let has_volatile = specs.iter().any(|spec| spec.volatile_inner.is_some());
    if has_volatile {
        for spec in &specs {
            if spec.flatten {
                return Err(syn::Error::new(
                    spec.ident.span(),
                    "#[derive(Config)] 不支持 #[serde(flatten)] 字段与 Volatile<T> 字段出现在同一个结构体里",
                ));
            }
        }
    }

    let schema_entries = specs
        .iter()
        .filter(|spec| !spec.flatten)
        .map(|spec| {
            let schema = field_schema_expr(spec)?;
            let name = &spec.name;
            Ok(quote!((#name, #schema)))
        })
        .collect::<syn::Result<Vec<_>>>()?;

    let schema_impl = quote! {
        impl ::cordis_core::schema::Schema for #ident {
            fn schema() -> ::cordis_core::schema::SchemaNode {
                ::cordis_core::schema::SchemaNode::object([#(#schema_entries),*])
            }
        }
    };

    let config_impl = if has_volatile {
        let builders = specs
            .iter()
            .map(|spec| {
                let field = &spec.ident;
                let name = &spec.name;
                let value = match &spec.volatile_inner {
                    Some(inner) => quote!(
                        ::cordis_core::schema::__private::volatile_field::<#inner>(&__resolved, #name)?
                    ),
                    None => {
                        let ty = &spec.ty;
                        quote!(
                            ::cordis_core::schema::__private::field_from_value::<#ty>(&__resolved, #name)?
                        )
                    }
                };
                Ok(quote!(#field: #value))
            })
            .collect::<syn::Result<Vec<_>>>()?;
        let raws = specs.iter().map(|spec| {
            let field = &spec.ident;
            let name = &spec.name;
            match &spec.volatile_inner {
                Some(_) => {
                    quote!((#name, ::cordis_core::schema::__private::volatile_raw(&self.#field)))
                }
                None => quote!((#name, ::cordis_core::schema::__private::field_raw(&self.#field))),
            }
        });
        let refs = specs
            .iter()
            .filter(|spec| spec.volatile_inner.is_some())
            .map(|spec| {
                let field = &spec.ident;
                let name = &spec.name;
                quote!({
                    let __path = ::cordis_core::schema::ConfigPath::from_segments([
                        ::cordis_core::schema::PathSeg::Key(::std::string::String::from(#name)),
                    ]);
                    (__path.clone(), self.#field.handle(__path))
                })
            });
        quote! {
            impl ::cordis_core::Config for #ident {
                fn schema() -> ::cordis_core::schema::SchemaNode {
                    <Self as ::cordis_core::schema::Schema>::schema()
                }

                fn validate(
                    raw: &::cordis_core::schema::__private::JsonValue,
                ) -> ::std::result::Result<Self, ::cordis_core::schema::ValidationError> {
                    let __resolved = ::cordis_core::schema::resolve(
                        &<Self as ::cordis_core::schema::Schema>::schema(),
                        raw,
                        &::cordis_core::schema::ResolveOptions::default(),
                    )?;
                    ::std::result::Result::Ok(Self {
                        #(#builders),*
                    })
                }

                fn to_raw(&self) -> ::cordis_core::schema::__private::JsonValue {
                    ::cordis_core::schema::__private::object_of([#(#raws),*])
                }

                fn volatile_refs(
                    &self,
                ) -> ::std::vec::Vec<(
                    ::cordis_core::schema::ConfigPath,
                    ::cordis_core::schema::VolatileHandle,
                )> {
                    ::std::vec![#(#refs),*]
                }
            }
        }
    } else {
        quote! {
            impl ::cordis_core::Config for #ident {
                fn schema() -> ::cordis_core::schema::SchemaNode {
                    <Self as ::cordis_core::schema::Schema>::schema()
                }

                fn validate(
                    raw: &::cordis_core::schema::__private::JsonValue,
                ) -> ::std::result::Result<Self, ::cordis_core::schema::ValidationError> {
                    let __resolved = ::cordis_core::schema::resolve(
                        &<Self as ::cordis_core::schema::Schema>::schema(),
                        raw,
                        &::cordis_core::schema::ResolveOptions::default(),
                    )?;
                    ::cordis_core::schema::__private::from_resolved::<Self>(&__resolved)
                }

                fn to_raw(&self) -> ::cordis_core::schema::__private::JsonValue {
                    ::cordis_core::schema::__private::to_raw(self)
                }
            }
        }
    };

    Ok(quote! {
        #schema_impl
        #config_impl
    })
}

fn parse_field(field: &Field) -> syn::Result<FieldSpec> {
    let ident = field
        .ident
        .clone()
        .ok_or_else(|| syn::Error::new(field.span(), "#[derive(Config)] 只支持具名字段"))?;
    let name = ident.to_string();
    let ty = field.ty.clone();
    let volatile_inner = volatile_inner(&ty)?;
    if volatile_inner.is_none() && contains_volatile(&ty) {
        return Err(syn::Error::new(
            ty.span(),
            "Volatile<T> 只能是配置结构体的直接字段类型（Option<Volatile<T>> / Vec<Volatile<T>> 这类嵌套写不出稳定路径）",
        ));
    }
    let mut spec = FieldSpec {
        ident,
        ty,
        name,
        volatile_inner,
        flatten: false,
        lazy: false,
        default: None,
        required: false,
        loose: false,
        min: None,
        max: None,
        step: None,
        pattern: None,
        description: None,
        link: None,
        comment: None,
        role: None,
        hidden: false,
        deprecated: false,
        experimental: false,
    };
    for attr in &field.attrs {
        if attr.path().is_ident("config") {
            parse_config_attr(attr, &mut spec)?;
        } else if attr.path().is_ident("serde") && serde_flatten(attr)? {
            spec.flatten = true;
        }
    }
    Ok(spec)
}

/// 字段类型是 `Volatile<T>` 时返回 `T`；其它类型返回 `None`。
fn volatile_inner(ty: &Type) -> syn::Result<Option<Type>> {
    let Type::Path(path) = ty else {
        return Ok(None);
    };
    let Some(last) = path.path.segments.last() else {
        return Ok(None);
    };
    if last.ident != "Volatile" {
        return Ok(None);
    }
    let PathArguments::AngleBracketed(args) = &last.arguments else {
        return Err(syn::Error::new(
            last.span(),
            "Volatile 需要一个类型参数：Volatile<T>",
        ));
    };
    for arg in &args.args {
        if let GenericArgument::Type(inner) = arg {
            return Ok(Some(inner.clone()));
        }
    }
    Err(syn::Error::new(
        last.span(),
        "Volatile 需要一个类型参数：Volatile<T>",
    ))
}

/// 类型里任意位置（不含顶层）出现 `Volatile<...>`。
fn contains_volatile(ty: &Type) -> bool {
    match ty {
        Type::Path(path) => {
            for segment in &path.path.segments {
                if let PathArguments::AngleBracketed(args) = &segment.arguments {
                    for arg in &args.args {
                        if let GenericArgument::Type(inner) = arg {
                            if segment.ident == "Volatile" || contains_volatile(inner) {
                                return true;
                            }
                        }
                    }
                }
            }
            false
        }
        Type::Reference(reference) => contains_volatile(&reference.elem),
        _ => false,
    }
}

fn parse_config_attr(attr: &Attribute, spec: &mut FieldSpec) -> syn::Result<()> {
    attr.parse_nested_meta(|meta| {
        if meta.path.is_ident("default") {
            if meta.input.peek(Token![=]) {
                let expr: Expr = meta.value()?.parse()?;
                spec.default = Some(DefaultValue::Expr(expr));
            } else {
                spec.default = Some(DefaultValue::TypeDefault);
            }
        } else if meta.path.is_ident("required") {
            spec.required = true;
        } else if meta.path.is_ident("loose") {
            spec.loose = true;
        } else if meta.path.is_ident("volatile") {
            if spec.volatile_inner.is_none() {
                return Err(meta.error(
                    "#[config(volatile)] 只能用在 Volatile<T> 类型的字段上：volatile 字段要能给出稳定引用",
                ));
            }
        } else if meta.path.is_ident("lazy") {
            spec.lazy = true;
        } else if meta.path.is_ident("min") {
            spec.min = Some(number_option(&meta, "min")?);
        } else if meta.path.is_ident("max") {
            spec.max = Some(number_option(&meta, "max")?);
        } else if meta.path.is_ident("step") {
            spec.step = Some(number_option(&meta, "step")?);
        } else if meta.path.is_ident("pattern") {
            let lit: LitStr = meta.value()?.parse()?;
            spec.pattern = Some(lit.value());
        } else if meta.path.is_ident("description") {
            let lit: LitStr = meta.value()?.parse()?;
            spec.description = Some(lit.value());
        } else if meta.path.is_ident("link") {
            let lit: LitStr = meta.value()?.parse()?;
            spec.link = Some(lit.value());
        } else if meta.path.is_ident("comment") {
            let lit: LitStr = meta.value()?.parse()?;
            spec.comment = Some(lit.value());
        } else if meta.path.is_ident("role") {
            let lit: LitStr = meta.value()?.parse()?;
            spec.role = Some(lit.value());
        } else if meta.path.is_ident("hidden") {
            spec.hidden = true;
        } else if meta.path.is_ident("deprecated") {
            spec.deprecated = true;
        } else if meta.path.is_ident("experimental") {
            spec.experimental = true;
        } else {
            return Err(meta.error(
                "未知的 config 选项（支持 default / required / loose / volatile / lazy / min / max / step / pattern / description / link / comment / role / hidden / deprecated / experimental）",
            ));
        }
        Ok(())
    })
}

fn number_option(meta: &syn::meta::ParseNestedMeta, name: &str) -> syn::Result<f64> {
    let expr: Expr = meta.value()?.parse()?;
    literal_f64(&expr).ok_or_else(|| {
        syn::Error::new(
            expr.span(),
            format!("#[config({name} = …)] 需要数字字面量（如 0 或 0.5）"),
        )
    })
}

fn literal_f64(expr: &Expr) -> Option<f64> {
    match expr {
        Expr::Lit(lit) => match &lit.lit {
            Lit::Int(int) => int.base10_parse::<f64>().ok(),
            Lit::Float(float) => float.base10_parse::<f64>().ok(),
            _ => None,
        },
        Expr::Unary(unary) if matches!(unary.op, syn::UnOp::Neg(_)) => {
            literal_f64(&unary.expr).map(|value| -value)
        }
        Expr::Group(group) => literal_f64(&group.expr),
        Expr::Paren(paren) => literal_f64(&paren.expr),
        _ => None,
    }
}

/// 字段上的 serde 属性：识别 `#[serde(flatten)]`，**编译期拒绝 `rename` / `rename_all`**。
///
/// schema 的键名永远是 Rust 字段名（resolve 产出的键也是它）；serde 的 rename 会让 serde 期望的
/// 键名与 schema 不一致（validate 报 `missing field`），所以直接拒绝而不是留到运行期。
fn serde_flatten(attr: &Attribute) -> syn::Result<bool> {
    let mut flatten = false;
    attr.parse_nested_meta(|meta| {
        if meta.path.is_ident("flatten") {
            flatten = true;
        } else if meta.path.is_ident("rename") || meta.path.is_ident("rename_all") {
            return Err(serde_rename_error(&meta));
        } else if meta.input.peek(Token![=]) {
            let _: Expr = meta.value()?.parse()?;
        } else if meta.input.peek(syn::token::Paren) {
            let content;
            syn::parenthesized!(content in meta.input);
            let _: TokenStream2 = content.parse()?;
        }
        Ok(())
    })?;
    Ok(flatten)
}

/// 结构体上的 serde 属性：同样拒绝 `rename` / `rename_all`（其余跳过）。
fn reject_serde_rename(attrs: &[Attribute]) -> syn::Result<()> {
    for attr in attrs {
        if !attr.path().is_ident("serde") {
            continue;
        }
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename") || meta.path.is_ident("rename_all") {
                return Err(serde_rename_error(&meta));
            }
            if meta.input.peek(Token![=]) {
                let _: Expr = meta.value()?.parse()?;
            } else if meta.input.peek(syn::token::Paren) {
                let content;
                syn::parenthesized!(content in meta.input);
                let _: TokenStream2 = content.parse()?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

fn serde_rename_error(meta: &syn::meta::ParseNestedMeta) -> syn::Error {
    meta.error(
        "#[derive(Config)] 不支持 serde 的 rename / rename_all：schema 的键名是 Rust 字段名，改名会让 validate 报 serde 的 missing field。请去掉 rename，或手写 impl Schema / impl Config",
    )
}

/// 字段的 `SchemaNode` 表达式（类型映射 + 元数据 + lazy）。
fn field_schema_expr(spec: &FieldSpec) -> syn::Result<TokenStream2> {
    let base = type_schema(&spec.ty)?;
    let mut expr = if spec.lazy {
        quote!(::cordis_core::schema::__private::lazy_schema(|| #base))
    } else {
        base
    };
    if let Some(default) = &spec.default {
        let value = match default {
            DefaultValue::Expr(expr) => quote!(#expr),
            DefaultValue::TypeDefault => {
                let ty = spec.volatile_inner.as_ref().unwrap_or(&spec.ty);
                quote!(::cordis_core::schema::__private::default_of::<#ty>())
            }
        };
        expr = quote!(#expr.default_value(#value));
    }
    if spec.required {
        expr = quote!(#expr.required());
    }
    if spec.loose {
        expr = quote!(#expr.loose());
    }
    if let Some(min) = spec.min {
        expr = quote!(#expr.min(#min));
    }
    if let Some(max) = spec.max {
        expr = quote!(#expr.max(#max));
    }
    if let Some(step) = spec.step {
        expr = quote!(#expr.step(#step));
    }
    if let Some(pattern) = &spec.pattern {
        let lit = LitStr::new(pattern, Span::call_site());
        expr = quote!(#expr.pattern(#lit));
    }
    if let Some(description) = &spec.description {
        let lit = LitStr::new(description, Span::call_site());
        expr = quote!(#expr.description(#lit));
    }
    if let Some(link) = &spec.link {
        let lit = LitStr::new(link, Span::call_site());
        expr = quote!(#expr.link(#lit));
    }
    if let Some(comment) = &spec.comment {
        let lit = LitStr::new(comment, Span::call_site());
        expr = quote!(#expr.comment(#lit));
    }
    if let Some(role) = &spec.role {
        let lit = LitStr::new(role, Span::call_site());
        expr = quote!(#expr.role(#lit));
    }
    if spec.hidden {
        expr = quote!(#expr.hidden());
    }
    if spec.deprecated {
        expr = quote!(#expr.deprecated());
    }
    if spec.experimental {
        expr = quote!(#expr.experimental());
    }
    Ok(expr)
}

/// 类型 → schema 表达式（类型映射表见 crate 文档）。
fn type_schema(ty: &Type) -> syn::Result<TokenStream2> {
    let Type::Path(path) = ty else {
        return Err(syn::Error::new(
            ty.span(),
            "不支持的配置字段类型：请用具名结构体（#[derive(Config)] 或手写 impl Schema）",
        ));
    };
    let Some(last) = path.path.segments.last() else {
        return Err(syn::Error::new(ty.span(), "不支持的配置字段类型"));
    };
    let name = last.ident.to_string();
    match name.as_str() {
        "String" | "str" => Ok(quote!(::cordis_core::schema::SchemaNode::string())),
        "bool" => Ok(quote!(::cordis_core::schema::SchemaNode::boolean())),
        "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32" | "u64" | "u128"
        | "usize" | "f32" | "f64" => Ok(quote!(::cordis_core::schema::SchemaNode::number())),
        "Value" => Ok(quote!(::cordis_core::schema::SchemaNode::any())),
        "Option" => {
            let inner = one_type_arg(last)?;
            type_schema(&inner)
        }
        "Volatile" => {
            let inner = one_type_arg(last)?;
            let inner_schema = type_schema(&inner)?;
            Ok(quote!(#inner_schema.volatile()))
        }
        "Vec" => {
            let inner = one_type_arg(last)?;
            let inner_schema = type_schema(&inner)?;
            Ok(quote!(
                ::cordis_core::schema::SchemaNode::array(#inner_schema)
            ))
        }
        "HashMap" | "BTreeMap" => {
            let args = type_args(last);
            if args.len() != 2 {
                return Err(syn::Error::new(
                    last.span(),
                    "HashMap / BTreeMap 字段需要两个类型参数：<K, V>",
                ));
            }
            let key_schema = type_schema(&args[0])?;
            let value_schema = type_schema(&args[1])?;
            Ok(quote!(
                ::cordis_core::schema::SchemaNode::dict(#value_schema, #key_schema)
            ))
        }
        _ => Ok(quote!(
            <#ty as ::cordis_core::schema::Schema>::schema()
        )),
    }
}

fn type_args(segment: &syn::PathSegment) -> Vec<Type> {
    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return Vec::new();
    };
    args.args
        .iter()
        .filter_map(|arg| match arg {
            GenericArgument::Type(ty) => Some(ty.clone()),
            _ => None,
        })
        .collect()
}

fn one_type_arg(segment: &syn::PathSegment) -> syn::Result<Type> {
    let args = type_args(segment);
    if args.len() != 1 {
        return Err(syn::Error::new(
            segment.span(),
            format!("{} 字段需要一个类型参数", segment.ident),
        ));
    }
    Ok(args.into_iter().next().expect("checked length"))
}
