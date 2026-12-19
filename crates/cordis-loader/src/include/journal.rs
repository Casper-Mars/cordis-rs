//! Include 的 journal 数据模型与三向对账（设计 §8.3 第 5 步 / §10.1 的 S-FS-02；L3 / L6）。
//!
//! 上游 `vendor/include/src/journal.ts` 的 Rust 对应面。记录形状（[`JournalRecord`] /
//! [`JournalChanges`] / [`EntryParent`] / [`Journal`]）只有一份，在 [`crate::patch`]（与写盘路径的
//! [`crate::patch::route_journal`] 同一处）；本模块放**记录 / 合并 / 恢复 / 对账 / 应用**的规则：
//!
//! - [`record`]：把一条树侧变更（[`EntryChange`]）折进 journal —— 新建是 `created: true` 的整份
//!   upsert，更新 / 移动是 `created: false` 的逐键 delta（[`diff_options`]），删除是 `Remove`；
//! - [`merge_records`] / [`merge`]：同 id 的两次改动合并（上游 `mergeRecords` / `merge`）——
//!   **后到的覆盖先到的**、**创建后立即删的条目不留痕**、同 id 先删后建得 `created = false`；
//! - [`restore`]：写盘失败时把取出的批合回 journal（合并走 [`merge_records`]，「改动不丢」）；
//! - [`reconcile`]：三向对账（旧文件表 / 内存 journal / 新文件表）—— **冲突一律文件赢**：冲突键
//!   从 journal 删掉、journal 项空了整条删；每个冲突回来一条 [`Conflict`]，由 [`report_conflicts`]
//!   记 `config conflict in <file>: entry <id> <reason>; file wins` 的 `loader` error 日志；
//! - [`apply_journal`]：把 journal 的改动按 [`EntryParent`] 叠到一份 entry 列表上（根列表 / 某个
//!   group 的 `config`：删除、新增、改键、搬父组）。
//!
//! **不在本模块**：`Include` 的读写循环 / drain / `flush` / `stop` / 持久化错误（接线在
//! [`crate::include`] 本体）；`route_journal`（写盘路径按归属分流 file / patch，归
//! [`crate::patch`]）；文件监听（M3）。

use std::collections::HashMap;

use cordis_core::Context;

use crate::entry::EntryOptions;
use crate::patch::{
    apply_changes_to_entry, detach_entry_at, flatten_meta, parent_matches, place_in_data,
    replace_entry_at, FlatMeta, Warn,
};
pub use crate::patch::{EntryParent, Journal, JournalChanges, JournalRecord};
use crate::tree::EntryChange;

/// 一条对账冲突（上游 `Conflict`）：`id` 是条目 id，`reason` 是原因（沿用 dsh 的英文句式）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    /// 冲突条目的 id。
    pub id: String,
    /// 冲突原因（英文；进 `config conflict in <file>: entry <id> <reason>; file wins`）。
    pub reason: String,
}

/// 把一条记录折进 journal（上游 `merge`）：同 id 只有一条，合并规则见 [`merge_records`]；
/// 合并结果为空（创建后立即删）就整条删掉。
pub fn merge(journal: &mut Journal, id: &str, record: JournalRecord) {
    match merge_records(journal.get(id), record) {
        Some(merged) => journal.insert(id, merged),
        None => {
            journal.remove(id);
        }
    }
}

/// 合并同一 id 的两条记录（上游 `mergeRecords`）：**后到的覆盖先到的**。
///
/// - 没有旧记录 → 直接用新的；
/// - 新的 `Remove`：旧记录是「新建且还没提交」的 upsert（`created: true`）→ 抵消，返回 `None`
///   （**创建后立即删的条目不留痕**）；否则结果就是 `Remove`；
/// - 旧的 `Remove` + 新的 upsert → 保留新记录的内容，`created` 一律是 `false`（它先被删掉、
///   又被建回来，不算「树第一次报告时它还不存在」）；
/// - 两条 upsert → `created` 沿用旧值；`parent` / `position` 只有新记录带 `parent`
///   （`Some`，树搬了它）时才取新值，否则沿用旧值；`changes` 逐键合并，同键新值覆盖旧值
///   （`None` 是删键，同样覆盖），键序是旧键在前、新键追加。
pub fn merge_records(older: Option<&JournalRecord>, newer: JournalRecord) -> Option<JournalRecord> {
    let Some(older) = older else {
        return Some(newer);
    };
    match newer {
        JournalRecord::Remove => match older {
            JournalRecord::Upsert { created: true, .. } => None,
            _ => Some(JournalRecord::Remove),
        },
        JournalRecord::Upsert {
            parent: newer_parent,
            position: newer_position,
            changes: newer_changes,
            ..
        } => match older {
            JournalRecord::Remove => Some(JournalRecord::Upsert {
                created: false,
                parent: newer_parent,
                position: newer_position,
                changes: newer_changes,
            }),
            JournalRecord::Upsert {
                created,
                parent: older_parent,
                position: older_position,
                changes: older_changes,
            } => {
                let relocated = newer_parent.is_some();
                Some(JournalRecord::Upsert {
                    created: *created,
                    parent: if relocated {
                        newer_parent
                    } else {
                        older_parent.clone()
                    },
                    position: if relocated {
                        newer_position
                    } else {
                        *older_position
                    },
                    changes: merge_changes(older_changes, newer_changes),
                })
            }
        },
    }
}

/// 逐键合并两份 changes：同键后到的覆盖先到的（删键 `None` 也覆盖），键序旧的在前、新的追加。
fn merge_changes(older: &JournalChanges, newer: JournalChanges) -> JournalChanges {
    let mut merged = older.clone();
    for (key, change) in newer {
        match merged.iter_mut().find(|(name, _)| *name == key) {
            Some((_, slot)) => *slot = change,
            None => merged.push((key, change)),
        }
    }
    merged
}

/// 把一次树侧变更记进 journal（上游 `record`），走 [`merge`] 的合并规则。
///
/// - 变更没有 `options`（移除）→ `Remove`；
/// - 没有 `legacy`（新建）→ `created: true`、`parent = Some(parent)`、`changes` 是整份选项去掉
///   `id` 的逐键快照（`created` 之后还没提交过）；
/// - 有 `legacy`（更新 / 移动）→ `created: false`、`changes = diff_options(legacy, options)`；
///   `parent` 只在 `change.from` 存在（同树内搬了父组）时才有（`Some(parent)`），否则是 `None`
///   （对齐上游 `parent: change.from ? parent : undefined`）。
///
/// `parent` 是变更后 entry 所在组的归属（根列表是 [`EntryParent::Root`]）；`position` 是它在
/// 该组 `data` 里的下标（按 `id` 找）。
pub fn record(journal: &mut Journal, change: &EntryChange, parent: EntryParent) {
    let id = change.id.as_str();
    let Some(options) = &change.options else {
        merge(journal, id, JournalRecord::Remove);
        return;
    };
    let position = change
        .group
        .data()
        .iter()
        .position(|entry| entry.id() == Some(id))
        .unwrap_or(0);
    let Some(legacy) = &change.legacy else {
        merge(
            journal,
            id,
            JournalRecord::Upsert {
                created: true,
                parent: Some(parent),
                position,
                changes: full_changes(options),
            },
        );
        return;
    };
    merge(
        journal,
        id,
        JournalRecord::Upsert {
            created: false,
            parent: change.from.is_some().then_some(parent),
            position,
            changes: diff_options(legacy, options),
        },
    );
}

/// 两份选项的逐键差异（上游 `diffOptions`）：跳过 `id`，值没变的键不记；旧有而新没有的键记成
/// 删键（`None`），新有而旧没有的记成写键（`Some`）。键序按旧键在前、新键追加。
pub fn diff_options(legacy: &EntryOptions, options: &EntryOptions) -> JournalChanges {
    let mut keys: Vec<&str> = Vec::new();
    for source in [legacy, options] {
        if let Some(object) = source.as_object() {
            for key in object.keys() {
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
        }
    }
    let mut changes = JournalChanges::new();
    for key in keys {
        if key == "id" {
            continue;
        }
        let before = legacy.get(key);
        let after = options.get(key);
        if before == after {
            continue;
        }
        changes.push((key.to_owned(), after.cloned()));
    }
    changes
}

/// 新建条目的整份快照（上游 `omit(options, ['id'])`）：除 `id` 以外的每个键都是写键。
fn full_changes(options: &EntryOptions) -> JournalChanges {
    let mut changes = JournalChanges::new();
    if let Some(object) = options.as_object() {
        for (key, value) in object.iter() {
            if key == "id" {
                continue;
            }
            changes.push((key.to_owned(), Some(value.clone())));
        }
    }
    changes
}

/// 把取出的批合回 journal（写路径失败时的 `restore`）：`journal` 是取批之后新到的改动（更晚），
/// `batch` 是先前取出的批（更早）；逐个 id 用 [`merge_records`] 把新改动合并进批（**后到的
/// 赢**），合并结果放回 `journal`（顺序按 `batch` 原有次序，批里没有的 id 追加在后）。
///
/// 写失败后批与新改动都还在 journal 里（改动不丢）；「创建后立即删」的抵消照常生效。
pub fn restore(journal: &mut Journal, mut batch: Journal) {
    for (id, record) in journal.iter() {
        merge(&mut batch, id, record.clone());
    }
    *journal = batch;
}

/// 三向对账（上游 `reconcile`；设计 §8.3 第 5 步）：**冲突一律文件赢**。
///
/// 输入：`journal`（内存里还没落盘的改动）、`base`（旧文件表）、`theirs`（新文件表），两张表都是
/// [`flatten_meta`] 的产物（按 id 打平的 `parent` / `options`）；`file_owned(id, key)` 限定只
/// 对账「文件能表达」的东西（`key = None` 是条目整体；patch 拥有的键 / patch 内嵌条目由它排除）。
///
/// 冲突项**从 journal 删掉或删键**（不是默默覆盖，也不是内存赢），回来的是 `Vec<Conflict>`；
/// 调用方用 [`report_conflicts`] 记 `config conflict in <file>: entry <id> <reason>; file wins`
/// 的 error 日志。逐条规则：
///
/// - `Remove` 记录：新文件里也没有 → 无冲突、整条删；新文件里还在，且旧文件里本来没有（文件里
///   新加的）或新文件改过（`modified in file, removed at runtime` / `added in file, removed at
///   runtime`）→ 冲突、整条删；新文件没变 → 保留（下一轮写盘再删）；
/// - upsert 记录：新文件里没有、旧文件里有 → 冲突（`removed in file, modified at runtime`）、
///   整条删；新文件里没有、旧文件里也没有 → 保留（运行时新建的条目，文件里没东西可冲突）；
/// - 条目还在 → `created` 清零（它已经在文件里了）；逐键看 file-owned 的键：文件没改（新旧文件
///   该键相等）或文件的值恰好等于内存改动后的值 → 无冲突；否则冲突（`key "<key>" modified both
///   in file and at runtime`）并把该键从 `changes` 删掉；
/// - 父组冲突：内存搬了（`parent` 是 `Some`）且文件也搬了（新父组不等于旧父组、也不等于内存
///   目标）→ 冲突（`moved both in file and at runtime`）、`parent` 清成 `None`（不搬了）；
/// - 收尾：`changes` 空了、且没有还要搬的父组（`parent` 为 `None` 或等于新文件里的父组）→
///   整条删。
pub fn reconcile(
    journal: &mut Journal,
    base: &HashMap<String, FlatMeta>,
    theirs: &HashMap<String, FlatMeta>,
    file_owned: &dyn Fn(&str, Option<&str>) -> bool,
) -> Vec<Conflict> {
    let mut conflicts = Vec::new();
    let ids: Vec<String> = journal.iter().map(|(id, _)| id.to_owned()).collect();
    for id in ids {
        if !file_owned(&id, None) {
            continue;
        }
        let Some(record) = journal.get(&id).cloned() else {
            continue;
        };
        let before = base.get(&id);
        let their = theirs.get(&id);
        match record {
            JournalRecord::Remove => {
                let Some(their) = their else {
                    journal.remove(&id);
                    continue;
                };
                let unchanged = before.is_some_and(|entry| entry.options == their.options);
                if before.is_none() || !unchanged {
                    let reason = if before.is_some() {
                        "modified in file, removed at runtime"
                    } else {
                        "added in file, removed at runtime"
                    };
                    conflicts.push(Conflict {
                        id: id.clone(),
                        reason: reason.to_owned(),
                    });
                    journal.remove(&id);
                }
            }
            JournalRecord::Upsert {
                parent,
                position,
                changes,
                ..
            } => {
                let Some(their) = their else {
                    if before.is_some() {
                        conflicts.push(Conflict {
                            id: id.clone(),
                            reason: "removed in file, modified at runtime".to_owned(),
                        });
                        journal.remove(&id);
                    }
                    continue;
                };
                let mut parent = parent;
                let mut changes = changes;
                let keys: Vec<String> = changes.iter().map(|(key, _)| key.clone()).collect();
                for key in keys {
                    if !file_owned(&id, Some(key.as_str())) {
                        continue;
                    }
                    let file_before = before.and_then(|entry| entry.options.get(&key));
                    let file_after = their.options.get(&key);
                    if file_before == file_after {
                        continue;
                    }
                    let runtime = changes
                        .iter()
                        .find(|(name, _)| name == &key)
                        .and_then(|(_, change)| change.as_ref());
                    if file_after == runtime {
                        continue;
                    }
                    conflicts.push(Conflict {
                        id: id.clone(),
                        reason: format!("key \"{key}\" modified both in file and at runtime"),
                    });
                    changes.retain(|(name, _)| name != &key);
                }
                if let (Some(target), Some(entry)) = (parent.as_ref(), before) {
                    let file_moved = their.parent != entry.parent;
                    if file_moved && !parent_matches(target, their.parent.as_deref()) {
                        conflicts.push(Conflict {
                            id: id.clone(),
                            reason: "moved both in file and at runtime".to_owned(),
                        });
                        parent = None;
                    }
                }
                let moved = parent
                    .as_ref()
                    .is_some_and(|target| !parent_matches(target, their.parent.as_deref()));
                if changes.is_empty() && !moved {
                    journal.remove(&id);
                } else {
                    journal.insert(
                        id.clone(),
                        JournalRecord::Upsert {
                            created: false,
                            parent,
                            position,
                            changes,
                        },
                    );
                }
            }
        }
    }
    conflicts
}

/// 一条对账冲突对应的 error 日志文案（沿用 dsh 的英文句式；结构化字段就是 `file` 与 `entry`，
/// 在这里渲染进文案）：`config conflict in <file>: entry <id> <reason>; file wins`。
pub fn conflict_message(file: &str, conflict: &Conflict) -> String {
    format!(
        "config conflict in {}: entry {} {}; file wins",
        file, conflict.id, conflict.reason
    )
}

/// 上报对账冲突：每个冲突记一条 `loader` 门面的 error 日志（文案见 [`conflict_message`]）。
///
/// `file` 是 include 文件的 `filename`（对账发生在重读文件之后，所以不是路径的显示形态）。
pub fn report_conflicts(ctx: &Context, file: &str, conflicts: &[Conflict]) {
    let logger = ctx.logger("loader");
    for conflict in conflicts {
        logger.error(conflict_message(file, conflict));
    }
}

/// 把 journal 的改动按 [`EntryParent`] 叠到 `data` 上（上游 `applyJournal`；设计 §8.3 的
/// `_schedule_apply` 里 `apply_journal(data, journal)` 那一步）。就地改 `data`：
///
/// - `Remove` → 按 id 从（含嵌套 group 子项的）列表里摘掉，找不到是 no-op；
/// - upsert 的条目不在列表里 → 用 `{ id }` + `changes` 造一条，按 `position` 插到 `parent`
///   （`None` / [`EntryParent::Root`] 是根列表，[`EntryParent::Group`] 是那个 group 的 `config`）；
///   `position` 超过列表长度就夹到末尾；父组找不到就告警 `cannot place entry %C: group %C not
///   found`（根列表的父组名按 `null` 报），条目不进列表；
/// - upsert 的条目在列表里 → 先应用 `changes`（`Some` 写键、`None` 删键）；`parent` 是 `Some`
///   且与当前父组不同 → 摘下来搬到 `parent` 的 `position`；父组找不到就告警 `cannot move entry
///   %C: group %C not found` 并放回原来的父组与下标（`changes` 已生效，对齐上游）；
///   `parent` 是 `None` 或与当前父组相同 → 不搬。
///
/// 与 [`crate::patch::route_journal`] 的 file 归属分支是同一份语义（`route_journal` 多一层
/// 「patch 归属的改动写进 patches」的分流，用于写盘路径）。
pub fn apply_journal(data: &mut Vec<EntryOptions>, journal: &Journal, warn: &Warn) {
    for (id, record) in journal.iter() {
        match record {
            JournalRecord::Remove => {
                if let Some(meta) = flatten_meta(data).remove(id) {
                    detach_entry_at(data, &meta.path);
                }
            }
            JournalRecord::Upsert {
                parent,
                position,
                changes,
                ..
            } => {
                let flat = flatten_meta(data);
                let Some(meta) = flat.get(id) else {
                    let mut options = EntryOptions::empty();
                    options.set_id(id);
                    apply_changes_to_entry(&mut options, changes);
                    let target = parent.as_ref().and_then(parent_id);
                    if !place_in_data(data, options, target, *position) {
                        (warn)(
                            "cannot place entry %C: group %C not found",
                            &[id, target.unwrap_or("null")],
                        );
                    }
                    continue;
                };
                let mut options = meta.options.clone();
                apply_changes_to_entry(&mut options, changes);
                let Some(target_parent) = parent else {
                    replace_entry_at(data, &meta.path, options);
                    continue;
                };
                let target = parent_id(target_parent);
                if target == meta.parent.as_deref() {
                    replace_entry_at(data, &meta.path, options);
                    continue;
                }
                detach_entry_at(data, &meta.path);
                if !place_in_data(data, options.clone(), target, *position) {
                    (warn)(
                        "cannot move entry %C: group %C not found",
                        &[id, target.unwrap_or("null")],
                    );
                    let position_before = meta.path.last().copied().unwrap_or(0);
                    place_in_data(data, options, meta.parent.as_deref(), position_before);
                }
            }
        }
    }
}

/// 父组的条目 id 形态（根列表是 `None`），给 `place_in_data` 用。
fn parent_id(parent: &EntryParent) -> Option<&str> {
    match parent {
        EntryParent::Root => None,
        EntryParent::Group(group) => Some(group.as_str()),
    }
}
