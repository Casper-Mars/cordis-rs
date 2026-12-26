//! v4 关系账本（方案 §5.10，D-P1-02-09）：读入时跑，位置在事件解码之后、stored events 校验之前。
//!
//! 基线 `session-format-v3-to-v4/src/relationships.ts` 的 `assertV4LifecycleRelationships` 状态机逐段移植：
//! turn / step 的开合与编号、tool 生命周期配对、表面替换、developer / system、PTC dispatch、llm/retry、
//! compaction、command / title、catalog 子会话去重。「不完整的尾」（开着的 turn / step / compaction）**不判错**——
//! 它正是崩溃恢复的输入。
//!
//! 与 TS 的两处口径说明：
//! - `provider` / `policyKey` 的链键按 **JSON 值**相等（TS 的 `Map` 键是 `===` 身份；实际取值都是字符串，两种口径同结果）；
//! - `developer/message` 的 `headerSeq` 规则复用 P1-01 的 `assert_developer_header`（码 `session.developer_header`），
//!   本模块的自有拒绝一律 `session.log_corrupt` + 消息前缀 `v4 relationship ledger:`。

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{DshError, ErrorCode};
use crate::session::{
    assert_developer_header, is_inherited_seed_marker, is_known_event_type, SessionEvent,
    SurfaceOp, MAX_SAFE_INTEGER,
};

/// 账本判的关系事件类型（TS 的 `RELATIONSHIP_TYPES`：5 个表面类型 + 3 个 step 事件类型 + 其余）。
const RELATIONSHIP_TYPES: [&str; 26] = [
    "system/message",
    "user/message",
    "developer/message",
    "assistant/message",
    "tool/result",
    "assistant/attempt",
    "turn/start",
    "turn/end",
    "step/start",
    "step/end",
    "tool/call",
    "request/header",
    "request/context",
    "tool/ptc-dispatch-start",
    "tool/ptc-dispatch",
    "llm/retry",
    "llm/retry-started",
    "session/title",
    "session/title-llm-request",
    "command/run",
    "command/done",
    "compaction/start",
    "compaction/summary",
    "compaction/end",
    "compaction/prune",
    "session/end-seed",
];

/// 必须落在开着的 step 里的事件（TS 的 `STEP_EVENT_TYPES`）。
const STEP_EVENT_TYPES: [&str; 3] = ["system/message", "developer/message", "assistant/attempt"];

/// 中断修补（TOOL_NOT_STARTED）那条消息的唯一合法文本（TS 的 `notStartedRepair`）。
const NOT_STARTED_TEXT: &str = "The tool call was interrupted before the Harness recorded it as started. Retry it if it is still needed.";

fn ledger_error(detail: impl AsRef<str>) -> DshError {
    DshError::new(
        ErrorCode::LogCorrupt,
        format!("v4 relationship ledger: {}", detail.as_ref()),
    )
}

fn describe(value: Option<&JsonValue>) -> String {
    match value {
        None => "missing".to_string(),
        Some(value) => value.to_string(),
    }
}

fn record<'a>(
    value: Option<&'a JsonValue>,
    subject: &str,
) -> Result<&'a JsonMap<String, JsonValue>, DshError> {
    match value {
        Some(JsonValue::Object(map)) => Ok(map),
        other => Err(ledger_error(format!(
            "{subject} requires an object, got {}",
            describe(other)
        ))),
    }
}

fn text(value: Option<&JsonValue>, subject: &str) -> Result<String, DshError> {
    match value {
        Some(JsonValue::String(raw)) if !raw.is_empty() => Ok(raw.clone()),
        other => Err(ledger_error(format!(
            "{subject} requires a nonempty string, got {}",
            describe(other)
        ))),
    }
}

fn array<'a>(value: Option<&'a JsonValue>, subject: &str) -> Result<&'a Vec<JsonValue>, DshError> {
    match value {
        Some(JsonValue::Array(items)) => Ok(items),
        other => Err(ledger_error(format!(
            "{subject} requires an array, got {}",
            describe(other)
        ))),
    }
}

fn count(value: Option<&JsonValue>, subject: &str) -> Result<u64, DshError> {
    match value.and_then(JsonValue::as_u64) {
        Some(raw) if raw <= MAX_SAFE_INTEGER => Ok(raw),
        _ => Err(ledger_error(format!(
            "{subject} must be a non-negative safe integer, got {}",
            describe(value)
        ))),
    }
}

fn earlier(value: Option<&JsonValue>, seq: u64, subject: &str) -> Result<u64, DshError> {
    let coordinate = count(value, subject)?;
    if coordinate >= seq {
        return Err(ledger_error(format!(
            "{subject} must name an earlier event (got {coordinate}, current seq {seq})"
        )));
    }
    Ok(coordinate)
}

/// JSON 数字与期望值按**值**相等（TS 的 !== 口径：1.0 === 1；非数字一律不等）。
fn json_number_equals(value: Option<&JsonValue>, expected: u64) -> bool {
    match value {
        Some(JsonValue::Number(number)) => {
            number.as_u64() == Some(expected)
                || number.as_f64().is_some_and(|raw| raw == expected as f64)
        }
        _ => false,
    }
}

/// 给账本的拒绝补上位置（§6.6 的消息三要素：路径 + 事件 seq + 规则）：`log_corrupt` 走前缀形，
/// 别的码（developer/message 沿用 P1-01 的 `session.developer_header`）在后面补一句位置。
fn locate(error: DshError, path: &Path, seq: u64) -> DshError {
    let message = error.message().to_string();
    if error.code() == ErrorCode::LogCorrupt {
        let detail = message
            .strip_prefix("v4 relationship ledger: ")
            .unwrap_or(message.as_str())
            .to_string();
        DshError::new(
            ErrorCode::LogCorrupt,
            format!(
                "v4 relationship ledger: {}: seq {seq}: {detail}",
                path.display()
            ),
        )
    } else {
        DshError::new(
            error.code(),
            format!(
                "{message} (v4 relationship ledger: {}: seq {seq})",
                path.display()
            ),
        )
    }
}

fn is_append(event: &SessionEvent) -> bool {
    matches!(&event.surface, Some(meta) if matches!(meta.op, SurfaceOp::Append))
}

fn event_data(event: &SessionEvent) -> Result<JsonMap<String, JsonValue>, DshError> {
    match event.data_json() {
        JsonValue::Object(map) => Ok(map),
        other => Err(ledger_error(format!(
            "event \"{}\" at seq {}: data must be a JSON object, got {other}",
            event.type_name(),
            event.seq.get()
        ))),
    }
}

#[derive(Debug, Clone)]
struct ToolState {
    name: Option<JsonValue>,
    arguments: Option<JsonValue>,
    started: bool,
}

#[derive(Debug, Clone)]
struct Compaction {
    id: String,
    command: Option<JsonValue>,
    turn: Option<u64>,
    seq: u64,
    summarized: bool,
}

#[derive(Debug, Clone)]
struct Dispatch {
    data: JsonMap<String, JsonValue>,
    settled: bool,
}

/// `provider` 维度的链（TS 的 `retryChains: Map<provider, Map<policyKey, ScheduledRetry>>`）。
type RetryChains = (Option<String>, Vec<(Option<String>, ScheduledRetry)>);

#[derive(Debug, Clone)]
struct ScheduledRetry {
    retry_id: String,
    retry: u64,
    turn: Option<JsonValue>,
    step: Option<JsonValue>,
    started: bool,
}

/// 一次读回的关系账本状态机（无状态跨读复用；每次读从零开始）。
struct Ledger<'a> {
    events: &'a [SessionEvent],
    /// 账本拒绝消息里的位置（§6.6：路径 + 事件 seq + 规则）。
    path: &'a Path,
    turn: Option<u64>,
    step: Option<u64>,
    next_turn: u64,
    next_step: u64,
    provider: Option<JsonValue>,
    surface: Vec<u64>,
    protected_head: Option<u64>,
    compaction: Option<Compaction>,
    tools: Vec<(String, ToolState)>,
    dispatches: Vec<(String, Dispatch)>,
    /// `provider` → 该 provider 下按 `policyKey` 分链的最新一次排程。
    retry_chains: Vec<RetryChains>,
    scheduled_retries: Vec<((String, u64), ScheduledRetry)>,
    retry_ids: Vec<String>,
    commands: Vec<String>,
    orphan_compactions: Vec<u64>,
}

fn value_key(value: Option<&JsonValue>) -> Option<String> {
    value.map(JsonValue::to_string)
}

impl<'a> Ledger<'a> {
    fn new(events: &'a [SessionEvent], path: &'a Path) -> Self {
        let mut orphan_compactions = Vec::new();
        let mut open: Option<u64> = None;
        for event in events {
            if !is_known_event_type(event.type_name()) {
                continue;
            }
            match event.type_name() {
                "compaction/start" => open = Some(event.seq.get()),
                "compaction/end" => open = None,
                "session/end-seed" => {
                    if let Some(seq) = open {
                        orphan_compactions.push(seq);
                    }
                    open = None;
                }
                _ => {}
            }
        }
        Self {
            events,
            path,
            turn: None,
            step: None,
            next_turn: 1,
            next_step: 1,
            provider: None,
            surface: Vec::new(),
            protected_head: None,
            compaction: None,
            tools: Vec::new(),
            dispatches: Vec::new(),
            retry_chains: Vec::new(),
            scheduled_retries: Vec::new(),
            retry_ids: Vec::new(),
            commands: Vec::new(),
            orphan_compactions,
        }
    }

    fn require_turn(&self, type_name: &str) -> Result<(), DshError> {
        if self.turn.is_none() {
            return Err(ledger_error(format!("{type_name} is outside an open turn")));
        }
        Ok(())
    }

    fn require_step(
        &self,
        event: &SessionEvent,
        data: &JsonMap<String, JsonValue>,
    ) -> Result<(), DshError> {
        if self.turn.is_none()
            || self.step.is_none()
            || data.get("turn").and_then(JsonValue::as_u64) != self.turn
            || data.get("step").and_then(JsonValue::as_u64) != self.step
        {
            return Err(ledger_error(format!(
                "{} does not match an open turn and step",
                event.type_name()
            )));
        }
        Ok(())
    }

    fn close_tools(&mut self, type_name: &str) -> Result<(), DshError> {
        if let Some((call_id, _)) = self.tools.first() {
            return Err(ledger_error(format!(
                "{type_name} leaves unresolved tool call {call_id}"
            )));
        }
        self.tools.clear();
        Ok(())
    }

    fn fold_surface(&mut self, event: &SessionEvent) -> Result<(), DshError> {
        let type_name = event.type_name();
        let is_surface = matches!(
            type_name,
            "system/message"
                | "user/message"
                | "developer/message"
                | "assistant/message"
                | "tool/result"
        );
        if !is_surface {
            return Ok(());
        }
        if type_name == "system/message"
            && !self.surface.is_empty()
            && self.protected_head.is_none()
        {
            return Err(ledger_error(
                "system/message requires a protected first surface head",
            ));
        }
        let Some(meta) = &event.surface else {
            return Ok(());
        };
        let seq = event.seq.get();
        match &meta.op {
            SurfaceOp::Append => {
                if type_name == "system/message" && self.surface.is_empty() {
                    self.protected_head = Some(seq);
                }
                self.surface.push(seq);
                Ok(())
            }
            SurfaceOp::Replace { start, end } => {
                let first = self.surface.iter().position(|item| *item == start.get());
                let last = self.surface.iter().position(|item| *item == end.get());
                let (Some(first), Some(last)) = (first, last) else {
                    return Err(ledger_error(format!(
                        "{type_name} replacement range is not on the current surface (startSeq {start}, endSeq {end})"
                    )));
                };
                if last < first {
                    return Err(ledger_error(format!(
                        "{type_name} replacement range is not on the current surface (startSeq {startSeq}, endSeq {endSeq} is reversed)",
                        startSeq = start,
                        endSeq = end
                    )));
                }
                let removed: Vec<u64> = self.surface[first..=last].to_vec();
                let sources: Vec<u64> = meta
                    .source_event_seqs
                    .iter()
                    .map(|item| item.get())
                    .collect();
                if removed.iter().any(|item| !sources.contains(item)) {
                    return Err(ledger_error(
                        "replacement sourceEventSeqs omit a shadowed surface node",
                    ));
                }
                if let Some(head) = self.protected_head {
                    if removed.contains(&head) {
                        if type_name != "system/message" || removed.len() != 1 {
                            return Err(ledger_error(
                                "surface replacement cannot shadow the protected system head",
                            ));
                        }
                        self.protected_head = Some(seq);
                    }
                }
                self.surface.splice(first..=last, [seq]);
                Ok(())
            }
        }
    }

    fn tool(
        &mut self,
        event: &SessionEvent,
        data: &JsonMap<String, JsonValue>,
    ) -> Result<(), DshError> {
        let type_name = event.type_name();
        if type_name == "tool/result" && !is_append(event) {
            return self.require_turn(type_name);
        }
        self.require_step(event, data)?;
        if type_name == "assistant/message" {
            let message = record(data.get("message"), "assistant message")?;
            for value in array(message.get("content"), "assistant content")? {
                let block = record(Some(value), "assistant content block")?;
                if block.get("type").and_then(JsonValue::as_str) != Some("tool-call") {
                    continue;
                }
                let id = text(block.get("id"), "tool call id")?;
                if self.tools.iter().any(|(key, _)| *key == id) {
                    return Err(ledger_error(format!(
                        "assistant/message repeats advertised tool call {id}"
                    )));
                }
                self.tools.push((
                    id,
                    ToolState {
                        name: block.get("name").cloned(),
                        arguments: block.get("arguments").cloned(),
                        started: false,
                    },
                ));
            }
            return Ok(());
        }
        let message = if type_name == "tool/result" {
            Some(record(data.get("message"), "tool result message")?)
        } else {
            None
        };
        let id_value = match message {
            Some(message) => message.get("toolCallId"),
            None => data.get("callId"),
        };
        let id = text(id_value, "tool call id")?;
        let Some(position) = self.tools.iter().position(|(key, _)| *key == id) else {
            return Err(ledger_error(format!(
                "{type_name} {id} has no advertised tool lifecycle"
            )));
        };
        match message {
            None => {
                let pending = &mut self.tools[position].1;
                if pending.started
                    || pending.name.as_ref() != data.get("name")
                    || pending.arguments.as_ref() != data.get("arguments")
                {
                    return Err(ledger_error(format!(
                        "tool/call {id} does not match one advertised tool call"
                    )));
                }
                pending.started = true;
            }
            Some(message) => {
                let started = self.tools[position].1.started;
                if !started && !not_started_repair(event, data, message, &id) {
                    return Err(ledger_error(format!(
                        "tool/result {id} is not the exact TOOL_NOT_STARTED repair"
                    )));
                }
                self.tools.remove(position);
            }
        }
        Ok(())
    }

    fn dispatch(
        &mut self,
        event: &SessionEvent,
        data: &JsonMap<String, JsonValue>,
    ) -> Result<(), DshError> {
        let type_name = event.type_name();
        self.require_turn(type_name)?;
        let id = text(data.get("subCallId"), "PTC subCallId")?;
        let root = text(data.get("rootCallId"), "PTC rootCallId")?;
        let parent = text(data.get("parentCallId"), "PTC parentCallId")?;
        let existing = self
            .dispatches
            .iter()
            .find(|(key, _)| *key == id)
            .map(|(_, dispatch)| dispatch);
        if let Some(existing) = existing {
            if existing.data.get("rootCallId").and_then(JsonValue::as_str) != Some(root.as_str()) {
                return Err(ledger_error("PTC dispatch changes its rootCallId"));
            }
        }
        if parent != root {
            let parent_root = self
                .dispatches
                .iter()
                .find(|(key, _)| *key == parent)
                .and_then(|(_, dispatch)| dispatch.data.get("rootCallId"))
                .and_then(JsonValue::as_str);
            if parent_root != Some(root.as_str()) {
                return Err(ledger_error(
                    "PTC parentCallId does not belong to rootCallId",
                ));
            }
        }
        if type_name == "tool/ptc-dispatch-start" {
            if existing.is_some() {
                return Err(ledger_error("PTC dispatch repeats subCallId"));
            }
            self.dispatches.push((
                id,
                Dispatch {
                    data: data.clone(),
                    settled: false,
                },
            ));
            return Ok(());
        }
        let Some(position) = self.dispatches.iter().position(|(key, _)| *key == id) else {
            return Err(ledger_error("PTC dispatch has no unique start"));
        };
        if self.dispatches[position].1.settled {
            return Err(ledger_error("PTC dispatch has no unique start"));
        }
        for key in ["rootCallId", "parentCallId", "name", "arguments"] {
            if self.dispatches[position].1.data.get(key) != data.get(key) {
                return Err(ledger_error("PTC dispatch does not match its start"));
            }
        }
        self.dispatches[position].1.settled = true;
        Ok(())
    }

    fn retry(
        &mut self,
        event: &SessionEvent,
        data: &JsonMap<String, JsonValue>,
    ) -> Result<(), DshError> {
        let type_name = event.type_name();
        let id = text(data.get("retryId"), "retryId")?;
        let attempt = count(data.get("retry"), "retry")?;
        if type_name == "llm/retry-started" {
            let Some(entry) = self
                .scheduled_retries
                .iter_mut()
                .find(|((retry_id, retry), _)| *retry_id == id && *retry == attempt)
            else {
                return Err(ledger_error(
                    "llm/retry-started pairs no prior scheduled attempt",
                ));
            };
            let scheduled = &mut entry.1;
            if scheduled.turn.as_ref() != data.get("turn")
                || scheduled.step.as_ref() != data.get("step")
            {
                return Err(ledger_error(
                    "llm/retry-started changes scheduled coordinates",
                ));
            }
            if scheduled.started {
                return Err(ledger_error(
                    "llm/retry-started repeats one scheduled attempt",
                ));
            }
            scheduled.started = true;
            return Ok(());
        }
        let current_step = self.step.or_else(|| self.next_step.checked_sub(1));
        if self.turn.is_none()
            || data.get("turn").and_then(JsonValue::as_u64) != self.turn
            || data.get("step").and_then(JsonValue::as_u64) != current_step
        {
            return Err(ledger_error(
                "llm/retry does not match the current turn and step",
            ));
        }
        if data.get("provider") != self.provider.as_ref() {
            return Err(ledger_error(
                "llm/retry provider does not match the open request/header",
            ));
        }
        let provider_key = value_key(data.get("provider"));
        let policy_key = value_key(data.get("policyKey"));
        let prior = self
            .retry_chains
            .iter()
            .find(|(provider, _)| *provider == provider_key)
            .and_then(|(_, chains)| chains.iter().find(|(policy, _)| *policy == policy_key))
            .map(|(_, scheduled)| scheduled.clone())
            .filter(|scheduled| {
                scheduled.turn.as_ref() == data.get("turn")
                    && scheduled.step.as_ref() == data.get("step")
            });
        match &prior {
            None => {
                if attempt != 1 {
                    return Err(ledger_error("llm/retry skips its policy attempt sequence"));
                }
                if self.retry_ids.contains(&id) {
                    return Err(ledger_error(
                        "llm/retry must keep one retryId per policy chain",
                    ));
                }
            }
            Some(scheduled) => {
                if attempt != scheduled.retry + 1 {
                    return Err(ledger_error("llm/retry skips its policy attempt sequence"));
                }
                if scheduled.retry_id != id {
                    return Err(ledger_error(
                        "llm/retry must keep one retryId per policy chain",
                    ));
                }
            }
        }
        let scheduled = ScheduledRetry {
            retry_id: id.clone(),
            retry: attempt,
            turn: data.get("turn").cloned(),
            step: data.get("step").cloned(),
            started: false,
        };
        match self
            .retry_chains
            .iter_mut()
            .find(|(provider, _)| *provider == provider_key)
        {
            Some((_, chains)) => {
                match chains.iter_mut().find(|(policy, _)| *policy == policy_key) {
                    Some((_, slot)) => *slot = scheduled.clone(),
                    None => chains.push((policy_key, scheduled.clone())),
                }
            }
            None => self
                .retry_chains
                .push((provider_key, vec![(policy_key, scheduled.clone())])),
        }
        self.scheduled_retries
            .push(((id.clone(), attempt), scheduled));
        self.retry_ids.push(id);
        Ok(())
    }

    fn compaction_owner(
        &self,
        data: Option<&JsonMap<String, JsonValue>>,
        subject: &str,
    ) -> Result<Compaction, DshError> {
        let (compaction_id, source_command_id) = match data {
            None => (None, None),
            Some(map) => (map.get("compactionId"), map.get("sourceCommandId")),
        };
        match &self.compaction {
            Some(compaction)
                if Some(&JsonValue::String(compaction.id.clone())) == compaction_id
                    && compaction.command.as_ref() == source_command_id =>
            {
                Ok(compaction.clone())
            }
            _ => Err(ledger_error(format!(
                "{subject} has no matching compaction/start"
            ))),
        }
    }

    fn span(
        &self,
        event: &SessionEvent,
        data: &JsonMap<String, JsonValue>,
    ) -> Result<(), DshError> {
        let range = record(data.get("shadowedRange"), "compaction shadowedRange")?;
        let start_seq = earlier(
            range.get("start"),
            event.seq.get(),
            "compaction range start",
        )?;
        let end_seq = earlier(range.get("end"), event.seq.get(), "compaction range end")?;
        let seqs = array(data.get("shadowedSeqs"), "compaction shadowedSeqs")?;
        let flat: Option<Vec<u64>> = seqs.iter().map(JsonValue::as_u64).collect();
        let exact = match (
            self.surface.iter().position(|item| *item == start_seq),
            self.surface.iter().position(|item| *item == end_seq),
        ) {
            (Some(first), Some(last)) if last >= first => flat
                .as_ref()
                .is_some_and(|flat| flat.as_slice() == &self.surface[first..=last]),
            _ => false,
        };
        if !exact {
            return Err(ledger_error(format!(
                "{} shadowedSeqs do not name an exact current surface span",
                event.type_name()
            )));
        }
        if let Some(head) = self.protected_head {
            if flat.is_some_and(|flat| flat.contains(&head)) {
                return Err(ledger_error(
                    "compaction cannot shadow the protected system head",
                ));
            }
        }
        Ok(())
    }

    fn compact(
        &mut self,
        event: &SessionEvent,
        data: &JsonMap<String, JsonValue>,
    ) -> Result<(), DshError> {
        let type_name = event.type_name();
        if type_name == "compaction/prune" || type_name == "compaction/summary" {
            self.span(event, data)?;
        }
        if type_name == "compaction/prune" {
            return Ok(());
        }
        if type_name == "compaction/start" {
            if self.compaction.is_some() {
                return Err(ledger_error("compaction/start overlaps an open compaction"));
            }
            let owner = match data.get("turn") {
                Some(JsonValue::Null) => None,
                other => Some(count(other, "compaction turn")?),
            };
            if owner != self.turn {
                return Err(ledger_error(
                    "compaction/start does not match the open turn",
                ));
            }
            self.compaction = Some(Compaction {
                id: text(data.get("compactionId"), "compactionId")?,
                command: data.get("sourceCommandId").cloned(),
                turn: owner,
                seq: event.seq.get(),
                summarized: false,
            });
            return Ok(());
        }
        let current = self.compaction_owner(Some(data), type_name)?;
        if current.turn != self.turn {
            return Err(ledger_error(format!(
                "{type_name} does not match the open turn"
            )));
        }
        if type_name == "compaction/summary" {
            if current.summarized {
                return Err(ledger_error("compaction/summary repeats"));
            }
            if let Some(compaction) = self.compaction.as_mut() {
                compaction.summarized = true;
            }
            return Ok(());
        }
        // TS 是 data['turn'] !== current.turn：严格按 JSON 值比。turn 为 null 开着的 compaction
        // 只认字面的 null（不是「缺字段」，更不是 "x" 这类别的值）。
        let turn_matches = match current.turn {
            Some(turn) => json_number_equals(data.get("turn"), turn),
            None => matches!(data.get("turn"), Some(JsonValue::Null)),
        };
        if !turn_matches {
            return Err(ledger_error("compaction/end changes its owner turn"));
        }
        if data.get("error").is_none() && !current.summarized {
            return Err(ledger_error(
                "successful compaction/end requires one summary",
            ));
        }
        self.compaction = None;
        Ok(())
    }

    /// 状态机的一步；拒绝一律补上「路径 + 事件 seq」（§6.6）。
    fn accept(&mut self, index: usize, event: &SessionEvent) -> Result<(), DshError> {
        let path = self.path;
        let seq = event.seq.get();
        self.accept_event(index, event)
            .map_err(|error| locate(error, path, seq))
    }

    fn accept_event(&mut self, index: usize, event: &SessionEvent) -> Result<(), DshError> {
        let type_name = event.type_name();
        if !is_known_event_type(type_name) || !RELATIONSHIP_TYPES.contains(&type_name) {
            return Ok(());
        }
        let data = event_data(event)?;
        if STEP_EVENT_TYPES.contains(&type_name) {
            self.require_step(event, &data)?;
        }
        if type_name.starts_with("turn/") {
            if let Some(compaction) = &self.compaction {
                if !self.orphan_compactions.contains(&compaction.seq) {
                    return Err(ledger_error(format!(
                        "{type_name} crosses an open compaction (compaction/start at seq {})",
                        compaction.seq
                    )));
                }
            }
        }
        self.fold_surface(event)?;
        match type_name {
            "turn/start" => {
                let turn = data.get("turn").and_then(JsonValue::as_u64);
                if self.turn.is_some() || turn != Some(self.next_turn) {
                    return Err(ledger_error("turn/start does not open the expected turn"));
                }
                self.turn = Some(self.next_turn);
                self.next_step = 1;
                self.tools.clear();
            }
            "turn/end" => {
                let turn = data.get("turn").and_then(JsonValue::as_u64);
                if self.turn.is_none() || turn != self.turn || self.step.is_some() {
                    return Err(ledger_error(
                        "turn/end does not match the open turn with no open step",
                    ));
                }
                self.close_tools(type_name)?;
                self.turn = None;
                self.next_turn += 1;
            }
            "step/start" => {
                let turn = data.get("turn").and_then(JsonValue::as_u64);
                let step = data.get("step").and_then(JsonValue::as_u64);
                if self.turn.is_none()
                    || turn != self.turn
                    || self.step.is_some()
                    || step != Some(self.next_step)
                {
                    return Err(ledger_error(
                        "step/start does not match the open turn and next step",
                    ));
                }
                self.step = Some(self.next_step);
            }
            "step/end" => {
                self.require_step(event, &data)?;
                self.close_tools(type_name)?;
                self.step = None;
                self.next_step += 1;
            }
            "assistant/message" | "tool/call" | "tool/result" => self.tool(event, &data)?,
            "developer/message" => assert_developer_header(event, &self.events[..index])?,
            "request/header" => {
                self.require_turn(type_name)?;
                let header = record(data.get("header"), "request header")?;
                let config = record(header.get("config"), "request config")?;
                self.provider = config.get("provider").cloned();
            }
            "request/context" => self.require_turn(type_name)?,
            "tool/ptc-dispatch-start" | "tool/ptc-dispatch" => self.dispatch(event, &data)?,
            "llm/retry" | "llm/retry-started" => self.retry(event, &data)?,
            "session/title" | "session/title-llm-request" => {
                title_sources(self.events, event, &data)?;
            }
            "command/run" => {
                let id = text(data.get("commandId"), "commandId")?;
                if self.commands.contains(&id) {
                    return Err(ledger_error(format!("command/run repeats commandId {id}")));
                }
                self.commands.push(id);
            }
            "command/done" => {
                let id = text(data.get("commandId"), "commandId")?;
                if !self.commands.contains(&id) {
                    return Err(ledger_error("command/done has no prior command/run"));
                }
                if let Some(source_seq) = data.get("sourceEventSeq") {
                    let coordinate =
                        earlier(Some(source_seq), event.seq.get(), "command sourceEventSeq")?;
                    let source = self
                        .events
                        .get(coordinate as usize)
                        .map(SessionEvent::type_name);
                    if data.get("kind").and_then(JsonValue::as_str) != Some("success")
                        || source == Some("command/run")
                        || source == Some("command/done")
                    {
                        return Err(ledger_error("command/done has invalid sourceEventSeq"));
                    }
                }
            }
            "compaction/start" | "compaction/summary" | "compaction/end" | "compaction/prune" => {
                self.compact(event, &data)?;
            }
            "user/message" => {
                let source = record(data.get("source"), "user message source")?;
                if !is_append(event)
                    && source.get("kind").and_then(JsonValue::as_str) == Some("compact-checkpoint")
                {
                    self.compaction_owner(Some(source), "compaction checkpoint")?;
                }
            }
            "session/end-seed" => self.compaction = None,
            _ => {}
        }
        Ok(())
    }
}

/// 合法的序号后缀（TS 的 `^(0|[1-9]\\d*)$` + 安全整数）。
fn is_canonical_count(suffix: &str) -> bool {
    if suffix.is_empty() || suffix.starts_with('0') {
        return suffix == "0";
    }
    if !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    suffix
        .parse::<u64>()
        .is_ok_and(|raw| raw <= MAX_SAFE_INTEGER)
}

/// `tool/result` 的 `forked-tool-result-*` 形状（TS `session-format-v3-to-v4/src/fork-result.ts` 的
/// `assertV4ForkResult`，T2 留下的那半边在 T6 补齐）：只对 `data.error.code == "TOOL_NOT_STARTED"` 且
/// `message.id` 以 `forked-tool-result-` 开头的 `tool/result` 生效；形状坏 → `session.log_corrupt`
/// （账本拒绝，消息带 id 与规则）。其它事件 / 其它 id 前缀原样放过（不是这一条管的）。
///
/// 两条身份口径（TS 同款）：append 的 fork 结果 `id` 后缀必须等于自己的 `seq`（不能带 `sourceEventSeqs`、
/// `surfaceOp` 必须是 `append`）；replace 的 fork 结果保留更早的身份（后缀 `< seq`），`sourceEventSeqs`
/// 必须恰好 `[后缀]`。
fn assert_v4_fork_result(event: &SessionEvent) -> Result<(), DshError> {
    if event.type_name() != "tool/result" {
        return Ok(());
    }
    let data = event_data(event)?;
    let Some(JsonValue::Object(error)) = data.get("error") else {
        return Ok(());
    };
    if error.get("code").and_then(JsonValue::as_str) != Some("TOOL_NOT_STARTED") {
        return Ok(());
    }
    let Some(JsonValue::Object(message)) = data.get("message") else {
        return Ok(());
    };
    let Some(JsonValue::String(id)) = message.get("id") else {
        return Ok(());
    };
    if !id.starts_with("forked-tool-result-") {
        return Ok(());
    }
    let invalid =
        |detail: String| ledger_error(format!("invalid V4 not-started fork result: {detail}"));
    let Some(JsonValue::Object(source)) = message.get("source") else {
        return Err(invalid(format!(
            "tool/result message \"{id}\" needs a source object"
        )));
    };
    let Some(JsonValue::String(call_id)) = source.get("callId") else {
        return Err(invalid(format!(
            "tool/result message \"{id}\" needs a string source.callId"
        )));
    };
    let prefix = format!("forked-tool-result-{call_id}-");
    let Some(suffix) = id.strip_prefix(&prefix) else {
        return Err(invalid(format!(
            "message id \"{id}\" must start with \"{prefix}\""
        )));
    };
    if !is_canonical_count(suffix) {
        return Err(invalid(format!(
            "message id \"{id}\" suffix \"{suffix}\" must be a canonical non-negative integer"
        )));
    }
    let sequence = suffix.parse::<u64>().unwrap_or(u64::MAX);
    let replacement = matches!(
        &event.surface,
        Some(meta) if matches!(meta.op, SurfaceOp::Replace { .. })
    );
    if replacement {
        if sequence >= event.seq.get() {
            return Err(invalid(format!(
                "a replacement fork result \"{id}\" must retain an earlier identity (sequence {sequence}, seq {})",
                event.seq.get()
            )));
        }
    } else if sequence != event.seq.get() {
        return Err(invalid(format!(
            "an append fork result \"{id}\" must carry its own seq (sequence {sequence}, seq {})",
            event.seq.get()
        )));
    }
    if error.get("name").and_then(JsonValue::as_str) != Some("ToolNotStartedError") {
        return Err(invalid(format!(
            "tool/result message \"{id}\" needs error.name ToolNotStartedError"
        )));
    }
    let sources: Vec<u64> = event
        .surface
        .as_ref()
        .map(|meta| meta.source_event_seqs.iter().map(|seq| seq.get()).collect())
        .unwrap_or_default();
    if replacement {
        if sources != [sequence] {
            return Err(invalid(format!(
                "a replacement fork result \"{id}\" must cite exactly sourceEventSeqs [{sequence}]"
            )));
        }
    } else {
        if !sources.is_empty() {
            return Err(invalid(format!(
                "an append fork result \"{id}\" must not carry sourceEventSeqs"
            )));
        }
        if !is_append(event) {
            return Err(invalid(format!(
                "an append fork result \"{id}\" needs surfaceOp \"append\""
            )));
        }
    }
    if message.get("role").and_then(JsonValue::as_str) != Some("tool")
        || message.get("isError").and_then(JsonValue::as_bool) != Some(true)
        || message.get("toolCallId").and_then(JsonValue::as_str) != Some(call_id.as_str())
    {
        return Err(invalid(format!(
            "tool/result message \"{id}\" must be a tool error for call {call_id}"
        )));
    }
    if source.get("kind").and_then(JsonValue::as_str) != Some("tool") {
        return Err(invalid(format!(
            "tool/result message \"{id}\" needs source.kind \"tool\""
        )));
    }
    let content = message.get("content").and_then(JsonValue::as_array);
    let text_ok = matches!(
        content.map(|items| items.as_slice()),
        Some([JsonValue::Object(block)])
            if block.get("type").and_then(JsonValue::as_str) == Some("text")
                && block.get("text").and_then(JsonValue::as_str).is_some()
    );
    if !text_ok {
        return Err(invalid(format!(
            "tool/result message \"{id}\" must hold exactly one text content block"
        )));
    }
    Ok(())
}

/// `tool/result` 是不是那条精确的 TOOL_NOT_STARTED 修补（TS 的 `notStartedRepair`）。
fn not_started_repair(
    event: &SessionEvent,
    data: &JsonMap<String, JsonValue>,
    message: &JsonMap<String, JsonValue>,
    call_id: &str,
) -> bool {
    let error = match data.get("error") {
        Some(JsonValue::Object(error)) => error,
        _ => return false,
    };
    if error.get("name").and_then(JsonValue::as_str) != Some("ToolNotStartedError")
        || error.get("code").and_then(JsonValue::as_str) != Some("TOOL_NOT_STARTED")
        || message.get("isError").and_then(JsonValue::as_bool) != Some(true)
        || event
            .surface
            .as_ref()
            .is_some_and(|meta| !meta.source_event_seqs.is_empty())
    {
        return false;
    }
    let Some(JsonValue::String(id)) = message.get("id") else {
        return false;
    };
    if id.starts_with(&format!("forked-tool-result-{call_id}-")) {
        return true;
    }
    let prefix = format!("interrupted-tool-result-{call_id}-");
    let Some(suffix) = id.strip_prefix(&prefix) else {
        return false;
    };
    if !is_canonical_count(suffix) {
        return false;
    }
    let Ok(content) = array(message.get("content"), "not-started content") else {
        return false;
    };
    content.len() == 1
        && matches!(&content[0], JsonValue::Object(block)
            if block.get("type").and_then(JsonValue::as_str) == Some("text")
                && block.get("text").and_then(JsonValue::as_str) == Some(NOT_STARTED_TEXT))
}

/// 继承切点（§5.4）：`assert_released_v4_relationships` 用它判 catalog 去重的范围。
fn inherited_cut_of(events: &[SessionEvent]) -> u64 {
    let mut cut = 0;
    for (index, event) in events.iter().enumerate() {
        if is_inherited_seed_marker(event) {
            cut = index as u64;
        }
    }
    cut
}

/// `session/title` / `session/title-llm-request` 的源引用规则（TS 的 `titleSources`）。
fn title_sources(
    events: &[SessionEvent],
    event: &SessionEvent,
    data: &JsonMap<String, JsonValue>,
) -> Result<(), DshError> {
    let type_name = event.type_name();
    let references = array(data.get("messageSeqs"), "title messageSeqs")?;
    if type_name == "session/title" {
        let is_user = record(data.get("source"), "title source")?
            .get("kind")
            .and_then(JsonValue::as_str)
            == Some("user");
        if references.is_empty() != is_user {
            return Err(ledger_error(
                "session/title messageSeqs must be empty exactly for a user title",
            ));
        }
    }
    let mut seen = BTreeSet::new();
    for value in references {
        let seq = earlier(Some(value), event.seq.get(), "title messageSeqs")?;
        let cited = match events.get(seq as usize) {
            Some(source) if source.type_name() == "user/message" => {
                let source_data = event_data(source)?;
                record(source_data.get("source"), "title input source")
                    .map(|source| source.get("kind").and_then(JsonValue::as_str) == Some("user"))
                    .unwrap_or(false)
            }
            _ => false,
        };
        if !seen.insert(seq) || !cited {
            return Err(ledger_error(format!(
                "{type_name} messageSeqs must cite distinct earlier human user/message events (got seq {seq})"
            )));
        }
    }
    if type_name != "session/title-llm-request" {
        return Ok(());
    }
    let messages = array(data.get("messages"), "title messages")?;
    let message = record(messages.first(), "title message")?;
    let content = array(message.get("content"), "title content")?;
    let source_kind = record(message.get("source"), "title source")
        .ok()
        .and_then(|source| source.get("kind"))
        .and_then(JsonValue::as_str);
    let block_is_text = matches!(content.first(), Some(JsonValue::Object(block)) if block.get("type").and_then(JsonValue::as_str) == Some("text"));
    if references.is_empty()
        || messages.len() != 1
        || message.get("role").and_then(JsonValue::as_str) != Some("user")
        || source_kind != Some("dsh-session-title-llm")
        || content.len() != 1
        || !block_is_text
    {
        return Err(ledger_error(
            "session/title-llm-request messages do not represent messageSeqs",
        ));
    }
    Ok(())
}

/// v4 关系账本（§5.10）：逐条过状态机；「不完整的尾」（开着的 turn / step / compaction）不判错。
///
/// 两遍（与 TS 的报错先后一致）：先跑 catalog 子会话去重那一遍，再进 lifecycle 状态机。
///
/// # Errors
///
/// 关系违例一律 `session.log_corrupt`（消息前缀 `v4 relationship ledger:`，并带「路径 + 事件 seq」），
/// `developer/message` 的 `headerSeq` 规则沿用 P1-01 的 `session.developer_header`（同样补一句位置）。
pub fn assert_released_v4_relationships(
    events: &[SessionEvent],
    path: &Path,
) -> Result<(), DshError> {
    // fork-result 形状整表先跑（TS 的 assertV4ForkResult 在关系账本之前）：形状坏即拒，
    // 不再按事件顺序与账本逐条交错（报错先后与 TS 一致）。
    for event in events {
        assert_v4_fork_result(event).map_err(|error| locate(error, path, event.seq.get()))?;
    }
    let cut = inherited_cut_of(events);
    let mut child_ids: Vec<String> = Vec::new();
    let mut child_names: Vec<String> = Vec::new();
    for event in events {
        if event.type_name() != "subagent/catalog" || event.seq.get() < cut {
            continue;
        }
        let seq = event.seq.get();
        let data = event_data(event).map_err(|error| locate(error, path, seq))?;
        if let Some(JsonValue::String(child_id)) = data.get("childId") {
            if child_ids.contains(child_id) {
                return Err(locate(
                    ledger_error(format!("duplicate catalog child {child_id}")),
                    path,
                    seq,
                ));
            }
            child_ids.push(child_id.clone());
        }
        if let Some(JsonValue::String(name)) = data.get("name") {
            if child_names.contains(name) {
                return Err(locate(
                    ledger_error(format!("duplicate catalog child name {name}")),
                    path,
                    seq,
                ));
            }
            child_names.push(name.clone());
        }
    }
    let mut ledger = Ledger::new(events, path);
    for (index, event) in events.iter().enumerate() {
        ledger.accept(index, event)?;
    }
    Ok(())
}
