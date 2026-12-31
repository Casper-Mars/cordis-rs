//! Agent 拥有的模型选择：值面读写、`modelSelection` 投影（v3）与模型切换通知（§4.1 / §5.2 / §5.3 / §6.5）。
//!
//! - **投影定义**在这里；**注册归驱动层的硬化模块**（方案 §4.6 末两行）；
//! - [`AgentModel`] 与上游 `e018ed8` 的 `AgentModel` 同形：`current` 的优先序是
//!   `pending → lastUsed → 活 options`，`select` 与已记录相等是空操作、只等于 options 的也**记一条
//!   `model/selection`**（账本 §5.3 / I8）；
//! - [`model_switch_notice`] 是切换通知那一条 `user/message` 的**纯构造**（文本与 `summary` 逐字同上游
//!   `e018ed8` 的 `modelSwitchNotice`）；何时插它（只在固定路由与上一请求头不同时）归驱动
//!   （`installModelSelection` 的 pre-step 监听者，账本 P106-B22）；
//! - `model/selection` **只进日志、不进派生消息**（§5.2：`derive_messages` 一行不改）。

use std::cell::Cell;
use std::fmt;
use std::rc::Rc;

use serde_json::Value as JsonValue;

use crate::agent::values::{
    AgentOptions, LiveOptions, ModelSelection, ModelSelectionProjectionState,
};
use crate::error::DshError;
use crate::session::{
    CoreEvent, EventInput, EventPayload, SessionEvent, SessionHeader, SessionLogOffset,
};
use crate::session_projection::ProjectionDefinition;
use crate::session_store::Session;
use crate::values::{
    ContentBlock, EpochHeader, Message, MessageId, MessageRole, MessageSource, TextBlock,
};

/// `modelSelection` 投影键（§5.3 / §5.2 的落盘事件名与投影键同名）。
pub const MODEL_SELECTION_PROJECTION_KEY: &str = "modelSelection";
/// `modelSelection` 投影状态版本（§5.3 / D-P1-06-08）。
pub const MODEL_SELECTION_STATE_VERSION: u64 = 3;
/// `model/selection` 的落盘事件名（词表已有，本单元只读写、不改词表）。
pub const MODEL_SELECTION_EVENT: &str = "model/selection";
/// `notice` 的 `summary` 长度上界（上游 `CONTEXT_SUMMARY_MAX_CHARS` = 120）。
pub const CONTEXT_SUMMARY_MAX_CHARS: usize = 120;
/// 切换通知的消息来源 `kind`（上游 `model-selection`）。
pub const MODEL_SELECTION_SOURCE_KIND: &str = "model-selection";

thread_local! {
    static NEXT_NOTICE_ID: Cell<u64> = const { Cell::new(1) };
}

/// 记录一次请求头用掉的选择（上游 `selectionOfHeader`）：适配器默认过的 `reasoningEffort` 不记，
/// 这样后面的请求仍然按适配器默认解析，而不是把它钉成一个显式选择。
///
/// # Errors
///
/// `session.message_shape`：请求头的 `provider` / `model` 是空串（校验器本应挡住）。
pub fn selection_of_header(header: &EpochHeader) -> Result<ModelSelection, DshError> {
    let effort_defaulted = header
        .adapter_defaults
        .as_ref()
        .and_then(|defaults| defaults.reasoning_effort)
        == Some(true);
    let effort = if effort_defaulted {
        None
    } else {
        header.config.reasoning_effort.clone()
    };
    ModelSelection::new(
        header.config.provider.clone(),
        header.config.model.clone(),
        effort,
    )
}

/// 纯 fold：按一条事件推进 `modelSelection` 状态（§5.3 v3）。
///
/// - `model/selection` ⇒ 记成 `pending`（与已记的 `pending` 相等就原状态）；
/// - `request/header` ⇒ `lastUsed` = 头里的 `provider/model/effort`（适配器默认过的 effort 缺省），
///   `pending` 与之相等即清；
/// - 其它事件 ⇒ 原状态。
///
/// 相邻两次都不变时返回**同一份状态**（上游的引用相等；调用方按值比较即可）。
///
/// # Errors
///
/// `model/selection` 的载荷不是合法的选择（`session.message_shape`）。
pub fn apply_model_selection(
    state: &ModelSelectionProjectionState,
    event: &SessionEvent,
) -> Result<ModelSelectionProjectionState, DshError> {
    match &event.payload {
        EventPayload::Opaque { type_name, data } if type_name == MODEL_SELECTION_EVENT => {
            let selection = ModelSelection::from_json(data)?;
            if ModelSelection::same_selection(state.pending.as_ref(), Some(&selection)) {
                return Ok(state.clone());
            }
            Ok(ModelSelectionProjectionState {
                last_used: state.last_used.clone(),
                pending: Some(selection),
            })
        }
        EventPayload::Core(CoreEvent::RequestHeader(header_event)) => {
            let last_used = selection_of_header(&header_event.header)?;
            let pending =
                if ModelSelection::same_selection(state.pending.as_ref(), Some(&last_used)) {
                    None
                } else {
                    state.pending.clone()
                };
            if ModelSelection::same_selection(state.last_used.as_ref(), Some(&last_used))
                && pending == state.pending
            {
                return Ok(state.clone());
            }
            Ok(ModelSelectionProjectionState {
                last_used: Some(last_used),
                pending,
            })
        }
        _ => Ok(state.clone()),
    }
}

/// `modelSelection` 投影定义（键 `modelSelection` / `stateVersion 3`）。
///
/// **注册归驱动层的硬化模块**（方案 §4.6）：拿到 `sessionProjections` 服务后用
/// [`crate::session_projection::SessionProjectionRegistry::register`] 注册它即可，本模块不注册。
pub fn model_selection_projection() -> ProjectionDefinition<ModelSelectionProjectionState> {
    ProjectionDefinition::new(
        MODEL_SELECTION_PROJECTION_KEY,
        |_header: &SessionHeader, _offset: SessionLogOffset| {
            ModelSelectionProjectionState::default()
        },
        |state: &ModelSelectionProjectionState, event: &SessionEvent| {
            apply_model_selection(state, event)
        },
    )
    .with_state_version(MODEL_SELECTION_STATE_VERSION)
}

/// 折叠出一份完整日志的 `modelSelection` 状态（没有投影句柄时的读法：与投影**同一份** fold）。
///
/// # Errors
///
/// 见 [`apply_model_selection`]。
pub fn fold_model_selection(
    events: &[Rc<SessionEvent>],
) -> Result<ModelSelectionProjectionState, DshError> {
    let mut state = ModelSelectionProjectionState::default();
    for event in events {
        state = apply_model_selection(&state, event)?;
    }
    Ok(state)
}

/// 读一次 `modelSelection` 状态的端口（驱动侧把它接到投影句柄的 `state_of` 上）。
pub type ReadModelSelectionState = Rc<dyn Fn() -> Result<ModelSelectionProjectionState, DshError>>;

/// 一个 Agent 的模型选择面（§6.5 / 上游 `AgentModel`）：读 **不改已准备好的步**，写 **只影响还没开始
/// 准备的下一个 step**。
pub struct AgentModel {
    read_state: ReadModelSelectionState,
    session: Rc<Session>,
    options: LiveOptions,
}

impl AgentModel {
    /// 造一个模型选择面：`read_state` 读这个会话的 `modelSelection` 投影状态，`session` 收落盘的
    /// `model/selection`，`options` 是「一次选择 / 一个请求都还没记录」时的路由兜底（活取值）。
    pub fn new(
        read_state: ReadModelSelectionState,
        session: Rc<Session>,
        options: LiveOptions,
    ) -> Self {
        AgentModel {
            read_state,
            session,
            options,
        }
    }

    /// 已记录的倾向（`pending → lastUsed`）。`None` = 还没记录过任何选择。
    fn recorded(&self) -> Result<Option<ModelSelection>, DshError> {
        let state = (self.read_state)()?;
        Ok(state.pending.or(state.last_used))
    }

    /// 下一个要开始准备的 step 用的选择（§6.5）：`pending → lastUsed → 活 options`。
    ///
    /// 这次读**不**开始一个 step、也**不**改已经准备好的 step。返回 `None` = 三个来源都没有把
    /// `provider` 与 `model` 一起给出来（pre-step 据此报 `has no provider/model`，归驱动）。
    ///
    /// # Errors
    ///
    /// 投影读失败，或活 options 不合法（[`AgentOptions::validate`]）。
    pub fn current(&self) -> Result<Option<ModelSelection>, DshError> {
        if let Some(recorded) = self.recorded()? {
            return Ok(Some(recorded));
        }
        let snapshot = self.options.read();
        let Some(provider) = snapshot.provider.clone().filter(|text| !text.is_empty()) else {
            return Ok(None);
        };
        let Some(model) = snapshot.model.clone().filter(|text| !text.is_empty()) else {
            return Ok(None);
        };
        snapshot.validate(self.session.id())?;
        Ok(Some(ModelSelection::new(
            provider,
            model,
            snapshot.reasoning_effort.clone(),
        )?))
    }

    /// 换掉下一个 step 的完整选择（§6.5）：与已记录的选择相等 = **空操作**（不落日志）；
    /// 只等于活 options 的也**记一条 `model/selection`**。调用方自己负责模型可用性与能力校验。
    ///
    /// # Errors
    ///
    /// 投影读失败，或 `model/selection` 落盘被会话拒绝（例如会话还没公告完成）。
    pub fn select(&self, selection: &ModelSelection) -> Result<(), DshError> {
        if ModelSelection::same_selection(self.recorded()?.as_ref(), Some(selection)) {
            return Ok(());
        }
        let input = EventInput::new(
            EventPayload::Opaque {
                type_name: MODEL_SELECTION_EVENT.to_string(),
                data: selection.to_json(),
            },
            None,
        )?;
        self.session.append(input)?;
        Ok(())
    }

    /// 活取值面的当前快照（诊断 / 装配用）。
    pub fn options(&self) -> AgentOptions {
        self.options.read()
    }

    /// 这个会话（`select` 把选择落在这里）。
    pub fn session(&self) -> &Rc<Session> {
        &self.session
    }
}

/// 克隆共享同一份选择面（`AgentFace::model()` 每次回一份克隆：读的是同一个投影、同一条会话）。
impl Clone for AgentModel {
    fn clone(&self) -> Self {
        AgentModel {
            read_state: Rc::clone(&self.read_state),
            session: Rc::clone(&self.session),
            options: self.options.clone(),
        }
    }
}

impl fmt::Debug for AgentModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentModel")
            .field("session", &self.session.id())
            .finish_non_exhaustive()
    }
}

/// 两条选择在文案里的称呼（上游 `routeLabel`）：同 provider 只写 model，否则写 `provider/model`。
fn route_label(route: &ModelSelection, other: &ModelSelection) -> String {
    if route.provider() == other.provider() {
        route.model().to_string()
    } else {
        format!("{}/{}", route.provider(), route.model())
    }
}

/// 把一条 `notice` 的 `summary` 夹到 [`CONTEXT_SUMMARY_MAX_CHARS`]（上游 `boundContextSummary`）。
pub fn bound_context_summary(summary: &str) -> String {
    if summary.chars().count() <= CONTEXT_SUMMARY_MAX_CHARS {
        return summary.to_string();
    }
    let mut bounded: String = summary
        .chars()
        .take(CONTEXT_SUMMARY_MAX_CHARS - 1)
        .collect();
    bounded.push('…');
    bounded
}

/// 模型切换通知那一条 `user/message`（上游 `modelSwitchNotice`，§5.3 / 账本 P106-B22 的文案面）。
///
/// 文本逐字同上游：`[model changed: assistant turns above this point were generated by <from>; the
/// session continues with <to>]`；来源是 `{kind: "model-selection", form: "notice", summary: "<from> → <to>"}`
/// （`summary` 过 [`bound_context_summary`]）。
///
/// # Errors
///
/// `session.message_shape`：来源 `kind` 为空（此路不可达）。
pub fn model_switch_notice(
    previous: &ModelSelection,
    selected: &ModelSelection,
) -> Result<Message, DshError> {
    let from = route_label(previous, selected);
    let to = route_label(selected, previous);
    let text = format!(
        "[model changed: assistant turns above this point were generated by {from}; the session continues with {to}]"
    );
    let mut fields = serde_json::Map::new();
    fields.insert("form".into(), JsonValue::String("notice".into()));
    fields.insert(
        "summary".into(),
        JsonValue::String(bound_context_summary(&format!("{from} → {to}"))),
    );
    let source = MessageSource::new(MODEL_SELECTION_SOURCE_KIND, fields)?;
    let id = NEXT_NOTICE_ID.with(|next| {
        let id = next.get();
        next.set(id + 1);
        format!("{MODEL_SELECTION_SOURCE_KIND}-notice-{id}")
    });
    Ok(Message {
        id: MessageId::new(id)?,
        role: MessageRole::User,
        content: vec![ContentBlock::Text(TextBlock {
            text,
            extra: Default::default(),
        })],
        source,
        tool_call_id: None,
        is_error: None,
        extra: Default::default(),
    })
}
