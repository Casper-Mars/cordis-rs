//! fork 子日志的数据层准备（方案 §7.6 / §6.4；对齐 TS `session-data-persisted/src/index.ts` 的 `createData`
//! 与 `session-data/src/data-array.ts` 的 `appendInheritedSeedMarker`）。
//!
//! 数据层在 `persistence.create` **之前**跑完三步（与 TS 同序）：
//! 1. **校验**：`isSeeded` 与继承计数一致、`continuation` 从 `endSeq` 起连续、严格的继承切点
//!    （seeded 时切点必须等于日志末位、或切点处就是继承标记 —— TS `checkSessionLog('snapshot')`）；
//! 2. **补继承标记**：seeded 且切点处没有 `session/end-seed{inherited:true}` 时在日志末位补一个
//!    （TS `appendInheritedSeedMarker`）。只有「切点正好是日志末位」（`continuation` 为空）会走到补标记；
//!    非空但缺标记的 `continuation` 在第 1 步就被严检拒（TS 同条）；
//! 3. **表面回放**：复用 P1-01 的 `Session::from_data(..., Restore)`（TS `validateSessionLog('shared-frozen')`），
//!    不另写回放。不过就一个字节都不落。
//!
//! 子日志 = 父的前 `endSeq` 条（数据层经 `sessionPersistence.open(Read)` 读回）+ `continuation`；
//! 交给后端的是 `parentSource.continuation = 子日志[endSeq..]`（含补好的标记）与校验过的继承计数
//! （TS 的 `log.events.slice(parentSource.endSeq)` + `log.inheritedEventCount`）。
//!
//! 后端（`session_persistence_jsonl`）自己不做这些（TS 也不在 backend 回放）：它只做 `checkForkSource`
//! 的计数 / 连续性、等父的活跃写句柄落盘、读父前缀并把子日志写下去。

use std::path::PathBuf;
use std::rc::Rc;

use serde_json::json;

use crate::cancel::CancelToken;
use crate::error::{DshError, ErrorCode};
use crate::session::{
    is_inherited_seed_marker, snapshot_session_header, validate_inherited_cut_for_mode,
    ConstructionMode, SessionEvent, SessionHeader, SessionId, SessionLogOffset, UnixMillis,
    MAX_SAFE_INTEGER,
};
use crate::session_data::array::ArraySessionData;
use crate::session_data::state::StateTable;
use crate::session_data::SessionData;
use crate::session_persistence::errors::format_unsupported;
use crate::session_persistence::{
    ParentSource, SessionAccess, SessionPersistence, SessionPersistenceOpenOptions,
};
use crate::session_store::Session;

/// 数据层准备好的 fork 子日志切片（交给 `persistence.create` 的那几项）。
pub(crate) struct PreparedFork {
    /// 校验过的继承切点（= `inheritedEventCount`；seeded 时等于 `parentSource.endSeq`）。
    pub(crate) inherited: SessionLogOffset,
    /// 交给后端的 `parentSource.endSeq`（父前缀长度）。
    pub(crate) end_seq: SessionLogOffset,
    /// 交给后端的 `parentSource.continuation`（子日志里父前缀之后那一段，含补好的继承标记）。
    pub(crate) continuation: Vec<Rc<SessionEvent>>,
}

/// 当前 Unix 毫秒（补继承标记的 `time`；TS 的 `Date.now()`）。
fn now_unix_millis() -> UnixMillis {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0);
    UnixMillis::new(millis.min(MAX_SAFE_INTEGER))
}

/// `checkForkSource` 的纯校验：继承计数一致 + `continuation` 从 `endSeq` 起连续
/// （消息与后端同款：计数不一致 → `session.inherited_cut`、不连续 → `session.seq_gap`）。
fn check_fork_source(
    header: &SessionHeader,
    inherited_event_count: Option<SessionLogOffset>,
    parent: &ParentSource,
) -> Result<SessionLogOffset, DshError> {
    let inherited = match (header.is_seeded, inherited_event_count) {
        (true, None) => {
            return Err(DshError::new(
                ErrorCode::InheritedCut,
                format!(
                    "session \"{}\" isSeeded but create carried no inheritedEventCount (expected the exact fork-inherited prefix length; cut 0, isSeeded true)",
                    header.id
                ),
            ))
        }
        (false, Some(count)) if count.get() != 0 => {
            return Err(DshError::new(
                ErrorCode::InheritedCut,
                format!(
                    "session \"{}\" isSeeded false but create carried inheritedEventCount {} (expected 0 for an unseeded session; cut {}, log length unknown)",
                    header.id,
                    count.get(),
                    count.get()
                ),
            ))
        }
        (_, Some(count)) => count,
        (false, None) => SessionLogOffset::new(0),
    };
    if header.is_seeded && inherited != parent.end_seq {
        return Err(DshError::new(
            ErrorCode::InheritedCut,
            format!(
                "session \"{}\": fork inherits {} events but shares {} with its parent \"{}\" (fork inheritedEventCount must equal parentSource.endSeq; cut {}, log length unknown)",
                header.id,
                inherited.get(),
                parent.end_seq.get(),
                parent.session_id,
                inherited.get()
            ),
        ));
    }
    for (index, event) in parent.continuation.iter().enumerate() {
        let expected = parent.end_seq.get() + index as u64;
        if event.seq.get() != expected {
            return Err(DshError::new(
                ErrorCode::SeqGap,
                format!(
                    "session \"{}\": fork continuation seq mismatch at index {} (expected {expected}, got {}); the continuation must continue the shared prefix contiguously from endSeq {}",
                    header.id,
                    index,
                    event.seq.get(),
                    parent.end_seq.get()
                ),
            ));
        }
    }
    Ok(inherited)
}

/// 校验 + 补继承标记 + 表面回放（TS `checkSessionLog('snapshot')` → `appendInheritedSeedMarker` →
/// `validateSessionLog('shared-frozen')`）。`prefix` 是父的前 `endSeq` 条。
///
/// `fork`（数据层自己的种子）与 `create_with_options(parent_source)` **共用这一份正文**：
/// 前者传自己的内存前缀，后者传从存储读回的父前缀。
///
/// # Errors
///
/// `session.inherited_cut`（计数不一致 / seeded 的切点不是末位也没有标记 / 切点超界）、
/// `session.seq_gap`（`continuation` 不连续）、`session.format_unsupported`（`prefix` 不够 `endSeq` 条）、
/// 表面回放的码（`session.log_corrupt` 包住原错，见 P1-01 的 Restore 口径）、`session.header_invalid`。
pub(crate) fn validate_fork_log(
    header: &SessionHeader,
    inherited_event_count: Option<SessionLogOffset>,
    parent: &ParentSource,
    prefix: &[SessionEvent],
) -> Result<PreparedFork, DshError> {
    let inherited = check_fork_source(header, inherited_event_count, parent)?;
    let end_seq = parent.end_seq;
    let prefix_len = usize::try_from(end_seq.get()).unwrap_or(usize::MAX);
    let Some(inherited_prefix) = prefix.get(..prefix_len) else {
        return Err(DshError::new(
            ErrorCode::FormatUnsupported,
            format!(
                "session \"{}\": fork source \"{}\" is not persisted through {end_seq} events (only {} prefix events were read)",
                header.id,
                parent.session_id,
                prefix.len()
            ),
        ));
    };
    let mut seed: Vec<SessionEvent> = inherited_prefix.to_vec();
    seed.extend(parent.continuation.iter().map(|event| (**event).clone()));
    // 1. 严格的继承切点校验（TS checkSessionLog('snapshot')）：seeded 时切点必须等于日志末位、
    //    或切点处就是继承标记；计数超界、未 seeded 却带非 0 计数也在这里拒。
    validate_inherited_cut_for_mode(
        header,
        true,
        Some(inherited),
        &seed,
        ConstructionMode::Create,
    )?;
    // 2. 补继承标记（TS appendInheritedSeedMarker）：切点处还没有标记（= 切点正好是日志末位）时在末位补一个。
    let cut = usize::try_from(inherited.get()).unwrap_or(usize::MAX);
    if header.is_seeded && !seed.get(cut).is_some_and(is_inherited_seed_marker) {
        let seq = seed.len() as u64;
        seed.push(SessionEvent::from_json(
            &json!({
                "type": "session/end-seed",
                "seq": seq,
                "time": now_unix_millis().get(),
                "data": { "inherited": true },
            }),
            seq as usize,
        )?);
    }
    // 3. 表面回放（TS validateSessionLog('shared-frozen')）：复用 P1-01 的 Restore 口径，不另写回放。
    let candidate: Rc<dyn SessionData> = Rc::new(ArraySessionData::new(
        snapshot_session_header(&header.id, header)?,
        inherited,
        seed.iter().cloned().map(Rc::new).collect(),
        StateTable::new(),
    ));
    Session::from_data(candidate, ConstructionMode::Restore)?;
    let slice_from = prefix_len.min(seed.len());
    Ok(PreparedFork {
        inherited,
        end_seq,
        continuation: seed[slice_from..].iter().cloned().map(Rc::new).collect(),
    })
}

/// 数据层 `create` 入口（`create_with_options` 带 `parent_source`）：先做不依赖存储的校验
/// （计数 / 连续性），再读父的前 `endSeq` 条，最后 `validate_fork_log`（校验 / 补标记 / 表面回放）。
/// 全程在 `persistence.create` **之前**：不过就一个字节都不落。
///
/// # Errors
///
/// 同 [`validate_fork_log`]，外加 `session.persistence_not_found`（父不存在）与父日志读回 / 排空屏障的码。
pub(crate) async fn prepare_fork_create(
    persistence: &Rc<dyn SessionPersistence>,
    header: &SessionHeader,
    inherited_event_count: Option<SessionLogOffset>,
    parent: &ParentSource,
    cancel: Option<&CancelToken>,
) -> Result<PreparedFork, DshError> {
    let inherited = check_fork_source(header, inherited_event_count, parent)?;
    let prefix =
        read_parent_prefix(persistence, &parent.session_id, parent.end_seq, cancel).await?;
    validate_fork_log(header, Some(inherited), parent, &prefix)
}

/// 读父的前 `endSeq` 条（数据层的子日志前缀）。
///
/// 父的活跃写句柄可能还缓冲着已接受事件：条数不够时先做一次服务级屏障（`persistence.flush`：
/// 排空全部活跃写句柄 + fsync，对齐后端 `forkPrefix` 的 settle），再读一次。
///
/// # Errors
///
/// `session.persistence_not_found`（父不存在）、父日志读回的码、屏障的码；
/// 父存储的条数仍不足 `endSeq` → `session.format_unsupported`（消息点明前缀不足，带父路径与条数）。
async fn read_parent_prefix(
    persistence: &Rc<dyn SessionPersistence>,
    parent_id: &SessionId,
    end_seq: SessionLogOffset,
    cancel: Option<&CancelToken>,
) -> Result<Vec<SessionEvent>, DshError> {
    let mut events = read_parent_log(persistence, parent_id, cancel).await?;
    if (events.len() as u64) < end_seq.get() {
        persistence.flush(cancel).await?;
        events = read_parent_log(persistence, parent_id, cancel).await?;
    }
    if (events.len() as u64) < end_seq.get() {
        // 这里的 path 只作错误消息的定位信息：stat 失败（IO / 取消）**不得**盖掉主码
        // `session.format_unsupported`（前缀不足才是这条分支要报的事）。取消已在 open / read / flush
        // 各步复查（上一行的 `persistence.flush(cancel)` 也带着同一个令牌），这里只放弃定位信息。
        let path = persistence
            .stat(parent_id, cancel)
            .await
            .ok()
            .flatten()
            .and_then(|snapshot| snapshot.location)
            .map(|location| location.path)
            .unwrap_or_else(|| PathBuf::from(format!("<session {parent_id}>")));
        return Err(format_unsupported(
            &path,
            &format!(
                "parent session \"{parent_id}\" is not persisted through {end_seq} events (stored log holds {})",
                events.len()
            ),
            &format!(
                "a fork child can only inherit a prefix its parent has stored (endSeq {} exceeds the stored log; nothing was written for the child)",
                end_seq.get()
            ),
        ));
    }
    events.truncate(usize::try_from(end_seq.get()).unwrap_or(usize::MAX));
    Ok(events)
}

/// 以只读句柄读父的整份已存日志（读回即关句柄）。
async fn read_parent_log(
    persistence: &Rc<dyn SessionPersistence>,
    parent_id: &SessionId,
    cancel: Option<&CancelToken>,
) -> Result<Vec<SessionEvent>, DshError> {
    let handle = persistence
        .open(
            parent_id,
            SessionAccess::Read,
            SessionPersistenceOpenOptions {
                cancel: cancel.cloned(),
            },
        )
        .await?;
    let read = handle.read(SessionLogOffset::new(0), None, cancel).await;
    let closed = handle.close().await;
    let events = read?;
    closed?;
    Ok(events.iter().map(|event| (**event).clone()).collect())
}
