//! 凭据 provider（P1-03 方案 §6.4）：[`DeepSeekApiKeyProvider`] impl `DeepSeekProvider` ——
//! 按名字从环境变量取 key，只在发往这个连接端点的请求上注 `x-api-key`。
//!
//! 三条边界：
//!
//! - **key 的值不外泄**：值只从 [`ApiKeySource::read`] 出来、只进 `x-api-key` 头；错误消息 / `Debug` /
//!   日志里都没有它（`RequestAuth` 的 `Debug` 走 `llm::transport::redacted_headers` 那条唯一规则）；
//! - **缺凭据与无效凭据分开**：没设 ⇒ 适配器调 [`DeepSeekProvider::missing_credential`]（点名 provider
//!   与变量名，并给出「设环境变量」的动作）；设了但空 / 只有空白 ⇒ `INVALID_CREDENTIAL`（修的是值，
//!   不是「去设一个」）；
//! - **凭据只发往这个连接的端点**：`resolve_auth` 先校验 `endpoint` 属于 `connection.base_url` 之下
//!   （等于它，或它后面接 `/...` 的子路径），别的端点一个头都不带。

use std::fmt;
use std::rc::Rc;

use crate::llm::{LlmError, LlmFailureCode};
use crate::llm_deepseek::{resolve_options, DeepSeekConnection, DeepSeekProvider, RequestAuth};

use super::options::ApiKeyOptions;
use super::source::{ApiKeySource, ProcessEnvSource};

/// 注入的凭据头名（方案 §6.3 的请求头表）。
pub const API_KEY_HEADER: &str = "x-api-key";

/// `provider_info` 的展示名（方案 §6.4：`DeepSeek API`）。
pub const PROVIDER_NAME: &str = "DeepSeek API";

/// api-key 凭据 provider：`DeepSeekProvider` 的环境变量实现。
///
/// 连接事实在构造时校验并冻结（`resolve_options`）：端点安全在那一刻判，之后每次操作读的都是同一份。
pub struct DeepSeekApiKeyProvider {
    api_key_env: String,
    connection: DeepSeekConnection,
    source: Rc<dyn ApiKeySource>,
}

impl DeepSeekApiKeyProvider {
    /// 用选项造一个 provider（凭据来源 = 进程环境，[`ProcessEnvSource`]）。
    ///
    /// # Errors
    ///
    /// `INVALID_CONFIG`：连接配置不合法（含缺省 `allow_insecure_http = false` 下的明文 `http://`
    /// 端点 —— 构造期就拒，一次传输都不发）。
    pub fn new(options: ApiKeyOptions) -> Result<Self, LlmError> {
        Self::with_source(options, Rc::new(ProcessEnvSource))
    }

    /// 用选项与注入的凭据来源造一个 provider（P1-09 的凭证服务走这一条）。
    ///
    /// # Errors
    ///
    /// 同 [`DeepSeekApiKeyProvider::new`]：`INVALID_CONFIG`。
    pub fn with_source(
        options: ApiKeyOptions,
        source: Rc<dyn ApiKeySource>,
    ) -> Result<Self, LlmError> {
        let connection = resolve_options(&options.connection)?;
        Ok(DeepSeekApiKeyProvider {
            api_key_env: options.api_key_env,
            connection,
            source,
        })
    }

    /// 取 key 的环境变量名。
    ///
    /// 消费者是**装配层与诊断面**（P1-14 的 profile 装配 / `doctor` 一类的自检）：要报「哪个变量没设」
    /// 时读它，别在别处再抄一遍变量名；provider 自己取 key 用的也是这一个名字。
    pub fn api_key_env(&self) -> &str {
        &self.api_key_env
    }
}

impl fmt::Debug for DeepSeekApiKeyProvider {
    // 手写：key 的值不在本结构里（每次 `resolve_auth` 现读）；来源打成 trait 对象，免得把测试替身里
    // 的 key 经 `{:?}` 漏出去。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeepSeekApiKeyProvider")
            .field("api_key_env", &self.api_key_env)
            .field("connection", &self.connection)
            .field("source", &"<dyn ApiKeySource>")
            .finish()
    }
}

impl DeepSeekProvider for DeepSeekApiKeyProvider {
    fn connection(&self) -> DeepSeekConnection {
        self.connection.clone()
    }

    fn resolve_auth(
        &self,
        connection: &DeepSeekConnection,
        endpoint: &str,
    ) -> Result<Option<RequestAuth>, LlmError> {
        // 凭据只发往这个连接自己的端点：别的端点一个头都不带（`Ok(None)` ⇒ 适配器按缺凭据报）。
        if !endpoint_belongs_to(&connection.base_url, endpoint) {
            return Ok(None);
        }
        // 没设 ⇒ `Ok(None)`：适配器转去调 `missing_credential`，文案与动作在那一条里给。
        let Some(value) = self.source.read(&self.api_key_env) else {
            return Ok(None);
        };
        // 设了但空 / 只有空白：修的是值不是「去设一个」，所以与缺凭据分开（方案 §6.4）。
        if value.trim().is_empty() {
            return Err(LlmError::with_code(
                LlmFailureCode::InvalidCredential,
                format!(
                    "llm-deepseek-api-key: the {PROVIDER_NAME} key from the environment variable {} is empty: fix the value itself (the variable is set, but blank)",
                    self.api_key_env
                ),
            ));
        }
        Ok(Some(RequestAuth::new(vec![(
            API_KEY_HEADER.to_string(),
            value,
        )])))
    }

    fn provider_name(&self) -> String {
        PROVIDER_NAME.to_string()
    }

    fn missing_credential(&self, _connection: &DeepSeekConnection, provider: &str) -> LlmError {
        LlmError::with_code(
            LlmFailureCode::MissingCredential,
            format!(
                "llm-deepseek-api-key: no credential for provider route \"{provider}\": set the environment variable {} to a {PROVIDER_NAME} key",
                self.api_key_env
            ),
        )
    }
}

/// `endpoint` 是否落在该连接的 `base_url` 之下：等于它，或是它后面接 `/...` 的子路径。
///
/// 不做前缀字符串比较（`.../anthropic-evil` 不算「下面」）：只有同一 authority + 同一路径段才算。
///
/// **这一层是防御性校验**：当前适配器传进来的 `endpoint` 恒是 `connection.base_url` 本身
/// （`llm_deepseek::adapter` 的 `generate`），所以在端到端链路上这条判定恒为真；留着它是为了
/// 「凭据只发往这个连接的端点」这条规则在端口层可断言、将来换调用方（例如发往别的路径）也不会
/// 把 key 带出去。
fn endpoint_belongs_to(base_url: &str, endpoint: &str) -> bool {
    if endpoint == base_url {
        return true;
    }
    let prefix = base_url.trim_end_matches('/');
    endpoint
        .strip_prefix(prefix)
        .is_some_and(|rest| rest.starts_with('/'))
}
