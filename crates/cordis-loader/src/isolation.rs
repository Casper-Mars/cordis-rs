//! entry 级 isolate / intercept 的 realm（L4、S-LD-09、D-M2-15；设计 §6.3 末段）。
//!
//! dsh 的 `isolate` 插件把 entry 的 `isolate` / `intercept` 两张表装进 entry 节点的原型链：
//! `isolate: { svc: true }` 走 **LocalRealm**（entry 私有，suffix `#<entry id>`），
//! `isolate: { svc: "<label>" }` 走 **GlobalRealm**（同 label 的 entry 共享，suffix `@<label>`，
//! 按「还有没有其他 entry 引用」回收）；`intercept` 是一层按服务名给的配置值。Rust 侧这两张表都
//! 写进 entry 节点的 `ScopeCell`（API-20 / D-M2-15）：查找顺序
//! 「本节点不可变覆盖 → 本节点 cell → 有效父节点」，所以**换表后已存在的子上下文 / fiber 立刻看见**
//! 新的表，祖先的覆盖链本身不动（K1）。
//!
//! ## 与 dsh 的两处实现差异（设计 §6.3 说的「M2 等价物」）
//!
//! 1. **realm 的身份是 `Label`，不是 JS `Symbol`**：`Label` 只能由 `Context::mint_label()` 铸造
//!    （API-20）。共享 realm 按 `(label 文本, 服务名)` 各存一枚 `Label` —— core 的服务表按
//!    `Label` 一个键存实现，两个不同的服务名共用一枚标签会在同一个标签上撞冲突；entry 私有
//!    realm 按 `(entry, 服务名)` 记在 entry 自己身上（[`RealmSlot`]）。
//! 2. **搬运只做判定、不做重挂**：dsh 的 `loader/patch-context` 在换表后把 `reflect.store` 里的
//!    实现从旧 label 搬到新 label。Rust 的 `Impl` 在 `provide` 时钉住标签（K2），没有换键的
//!    接缝，所以 M2 的等价物是「按 (旧 label, 新 label) 对每个服务名做一次搬运判定」：**旧标签上
//!    确有实现（当前实现搬不走）且标签变了** 时记一条 `expected service <name> to be implemented` 的
//!    warn（dsh 的同一句文案）。上游 `isolate.ts:110-117` 的条件是「该符号在 store 里有实现、但
//!    那条实现的 fiber 缺失（拿不到 delimiter、搬不了）」——Rust 没有 fiber 缺失这一态，M2 近似成
//!    「旧标签上有实现、搬不走」；**没人 provide 过的服务不告警**（上游在 `!impl` 时直接
//!    `continue`）。实现留在旧标签上，要它在新标签上生效得等重挂（L3）。
//!
//! `intercept` 表的值类型：`ConfigValue` 在边界转成 `serde_json::Value` 后包成
//! `Rc<serde_json::Value>` 存进 [`InterceptValue`]（合并 / 解释归
//! 服务自己的合并函数，内核只按层排优先级，K12）。服务侧用
//! `layer.downcast_ref::<serde_json::Value>()` 取回去。
//!
//! ## 范围
//!
//! 一张共享 realm 登记表在**一棵树及其子树**里共享（子树从所属 entry 的父树继承同一张表）；
//! 两个独立构造的树各自一张 —— Rust 侧不做模块级全局可变状态（设计 §6.3 的「跨 entry 共享」
//! 落在同一棵树的 entry 之间）。entry 被移除 / 选项换表时释放引用，引用归零就把 realm 收掉。

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

use cordis_core::{Context, InterceptValue, Label, ServiceName};

use crate::entry::EntryOptions;
use crate::value::ConfigValue;

/// 一格 realm 归属（`isolate` 表里的一个服务名）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RealmSlot {
    /// 归属种类。
    pub kind: RealmKind,
    /// 这一格的标签（私有 realm 是本次铸造的；共享 realm 是 `(label 文本, 服务名)` 那一枚）。
    pub label: Label,
}

/// realm 的两种（对齐 dsh 的 `LocalRealm` / `GlobalRealm`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RealmKind {
    /// `isolate: { name: true }`：entry 私有 realm（suffix `#<entry id>`）。
    Local,
    /// `isolate: { name: "<label>" }`：同 label 的 entry 共享（suffix `@<label>`）。
    Shared(String),
}

/// 共享 realm 的登记表（`GlobalRealm`）：`label 文本 → (服务名 → (Label, 引用数))`。
///
/// 引用归零就把这一格收掉（整张表空了连 `label 文本` 一起收掉）—— 旧 `Label` 不再被任何 entry
/// 解析到，下一个用同一 label 的 entry 会拿到新铸造的 `Label`（对齐 dsh 的 realm garbage
/// collection）。`LocalRealm` 不在这里（entry 私有，随 entry 一起丢）。
#[derive(Debug, Default)]
pub struct Realms {
    shared: RefCell<HashMap<String, HashMap<String, SharedSlot>>>,
}

#[derive(Debug, Clone, Copy)]
struct SharedSlot {
    label: Label,
    references: usize,
}

impl Realms {
    /// 空登记表。
    pub fn new() -> Rc<Realms> {
        Rc::new(Self::default())
    }

    /// 某个 `(label 文本, 服务名)` 当前的共享标签；没人引用（或已回收）就是 `None`。
    pub fn shared_label(&self, label: &str, name: &str) -> Option<Label> {
        self.shared
            .borrow()
            .get(label)
            .and_then(|names| names.get(name))
            .map(|slot| slot.label)
    }

    /// 还活着的共享 realm 数（按 `label` 文本算；诊断与断言用）。
    pub fn shared_count(&self) -> usize {
        self.shared.borrow().len()
    }

    /// 拿 `(label 文本, 服务名)` 的共享标签（没有就铸造一枚），引用数 +1。
    ///
    /// 跨树移动时 `Entry::transfer_realms` 也用它把归属在两张登记表之间搬过去（目标表已有这一格
    /// 就沿用那枚标签，不重铸）。
    pub(crate) fn acquire(&self, label: &str, name: &str, mint: impl FnOnce() -> Label) -> Label {
        let mut shared = self.shared.borrow_mut();
        let names = shared.entry(label.to_owned()).or_default();
        if let Some(slot) = names.get_mut(name) {
            slot.references += 1;
            return slot.label;
        }
        let id = mint();
        names.insert(
            name.to_owned(),
            SharedSlot {
                label: id,
                references: 1,
            },
        );
        id
    }

    /// 放掉一次共享引用；引用归零就把这一格收掉（整张表空了连 realm 一起收掉）。
    pub(crate) fn release(&self, label: &str, name: &str) {
        let mut shared = self.shared.borrow_mut();
        let Some(names) = shared.get_mut(label) else {
            return;
        };
        let Some(slot) = names.get_mut(name) else {
            return;
        };
        slot.references -= 1;
        if slot.references == 0 {
            names.remove(name);
        }
        if names.is_empty() {
            shared.remove(label);
        }
    }
}

/// 换表**前**一个候选服务名的现场（搬运判定的依据，见 [`compute_swap`]）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BeforeSwap {
    /// 服务名。
    pub name: String,
    /// 换表前从 entry 的 ctx 解析到的**覆盖标签**（自己那一格 + 祖先链；没有覆盖就是 `None`）。
    pub label: Option<Label>,
    /// 换表前这个名字在旧标签上有没有实现（`ctx.service(name)` 能解析到，即提供方 Active）。
    pub implemented: bool,
}

/// 一次换表的产物（[`compute_swap`] 的返回）。
pub(crate) struct ScopeSwap {
    /// 写进 `ScopeCell::replace_isolate` 的表。
    pub isolate: HashMap<ServiceName, Label>,
    /// 写进 `ScopeCell::replace_intercept` 的表。
    pub intercept: HashMap<ServiceName, InterceptValue>,
    /// 换表后的 realm 归属（存在 entry 上，供下一次换表与移除时释放）。
    pub slots: BTreeMap<String, RealmSlot>,
    /// 换表前每个候选服务名的现场（有效标签 + 旧标签上有没有实现）：调用方换表后再查一次标签，
    /// 标签变了且旧标签上确有实现就是「搬运判定」要告警的对象（见模块注释第 2 条）。
    pub before: Vec<BeforeSwap>,
}

/// 算一次换表：`options` 的 `isolate` / `intercept` 两张表与换表后的归属。
///
/// - `ctx` 是 entry 自己的上下文（这里只读**换表前**祖先链上的有效标签）；
/// - `previous` 是这条 entry 上一次的归属：没变的那一格沿用同一个 `Label`（不重新铸造、
///   共享引用不动），换 label 文本 / 从私有换共享 / 不再出现时放掉旧的共享引用；
/// - 未知形状（`isolate` 不是对象、值不是 `true` / 字符串）由 [`crate::entry::validate_options`]
///   在进树前拒绝，这里防御性地跳过。
pub(crate) fn compute_swap(
    ctx: &Context,
    options: &EntryOptions,
    previous: &BTreeMap<String, RealmSlot>,
    realms: &Realms,
) -> ScopeSwap {
    let mut isolate: HashMap<ServiceName, Label> = HashMap::new();
    let mut slots: BTreeMap<String, RealmSlot> = BTreeMap::new();
    let mut candidates: BTreeSet<String> = previous.keys().cloned().collect();

    if let Some(table) = options.isolate() {
        for (name, spec) in table.iter() {
            candidates.insert(name.to_owned());
            let old = previous.get(name);
            match spec {
                ConfigValue::Bool(true) => {
                    let label = match old {
                        Some(RealmSlot {
                            kind: RealmKind::Local,
                            label,
                        }) => *label,
                        _ => ctx.mint_label(),
                    };
                    if let Some(RealmSlot {
                        kind: RealmKind::Shared(text),
                        ..
                    }) = old
                    {
                        realms.release(text, name);
                    }
                    isolate.insert(Rc::from(name), label);
                    slots.insert(
                        name.to_owned(),
                        RealmSlot {
                            kind: RealmKind::Local,
                            label,
                        },
                    );
                }
                ConfigValue::Str(text) => {
                    let label = match old {
                        Some(RealmSlot {
                            kind: RealmKind::Shared(existing),
                            label,
                        }) if existing.as_str() == text.as_ref() => *label,
                        _ => realms.acquire(text, name, || ctx.mint_label()),
                    };
                    if let Some(RealmSlot {
                        kind: RealmKind::Shared(existing),
                        ..
                    }) = old
                    {
                        if existing.as_str() != text.as_ref() {
                            realms.release(existing, name);
                        }
                    }
                    isolate.insert(Rc::from(name), label);
                    slots.insert(
                        name.to_owned(),
                        RealmSlot {
                            kind: RealmKind::Shared(text.to_string()),
                            label,
                        },
                    );
                }
                _ => {}
            }
        }
    }
    // 新表里没有的名字：放掉旧的共享引用（私有 realm 直接丢，没有共享引用要还）。
    for (name, slot) in previous {
        if slots.contains_key(name) {
            continue;
        }
        if let RealmKind::Shared(text) = &slot.kind {
            realms.release(text, name);
        }
    }

    // 换表前的现场要在这里读（调用方随后就 replace_isolate / replace_intercept 了）：有效标签看
    // 覆盖链，有没有实现看 `ctx.service(name)`（此刻还解析在旧标签上）。
    let before = candidates
        .iter()
        .map(|name| BeforeSwap {
            name: name.clone(),
            label: ctx.scope_label(name),
            implemented: ctx.service(name).is_some(),
        })
        .collect();

    let mut intercept: HashMap<ServiceName, InterceptValue> = HashMap::new();
    if let Some(table) = options.intercept() {
        for (name, value) in table.iter() {
            let layer: InterceptValue = Rc::new(value.to_json());
            intercept.insert(Rc::from(name), layer);
        }
    }

    ScopeSwap {
        isolate,
        intercept,
        slots,
        before,
    }
}
