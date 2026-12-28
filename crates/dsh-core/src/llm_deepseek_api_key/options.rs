//! 装配选项（P1-03 方案 §6.4）：取 key 的环境变量名、连接配置、传输实现。

use std::fmt;
use std::rc::Rc;

use crate::llm::transport::Transport;
use crate::llm_deepseek::DeepSeekOptions;

/// 缺省的取 key 环境变量名（方案 §6.4）。
pub const DEFAULT_API_KEY_ENV: &str = "DEEPSEEK_API_KEY";

/// api-key provider 的装配选项：凭据从哪个环境变量取、连到哪儿、发请求用哪个传输实现。
///
/// `connection` 是**未校验**的输入（[`DeepSeekOptions`]）：provider 构造时用
/// `resolve_options` 校验并冻结成连接事实；端点安全（缺省拒明文 `http://`）就在那一步判。
#[derive(Clone)]
pub struct ApiKeyOptions {
    /// 取 key 的环境变量名（缺省 [`DEFAULT_API_KEY_ENV`]；名字可配）。
    pub api_key_env: String,
    /// 连接配置（未校验的输入）。
    pub connection: DeepSeekOptions,
    /// 传输实现（适配器用；provider 自己不发请求）。
    pub transport: Rc<dyn Transport>,
}

impl ApiKeyOptions {
    /// 全缺省的选项：`DEEPSEEK_API_KEY` + 缺省连接事实（官方端点、不放行明文）+ 给定的传输实现。
    pub fn new(transport: Rc<dyn Transport>) -> Self {
        ApiKeyOptions {
            api_key_env: DEFAULT_API_KEY_ENV.to_string(),
            connection: DeepSeekOptions::default(),
            transport,
        }
    }

    /// 换一个取 key 的环境变量名。
    #[must_use]
    pub fn with_api_key_env(mut self, name: impl Into<String>) -> Self {
        self.api_key_env = name.into();
        self
    }

    /// 换一份连接配置（未校验；provider 构造时才校验）。
    #[must_use]
    pub fn with_connection(mut self, connection: DeepSeekOptions) -> Self {
        self.connection = connection;
        self
    }
}

impl fmt::Debug for ApiKeyOptions {
    // 手写：传输是 trait 对象（没有 Debug 约束）；变量名与连接配置都不含凭据的值。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiKeyOptions")
            .field("api_key_env", &self.api_key_env)
            .field("connection", &self.connection)
            .field("transport", &"<dyn Transport>")
            .finish()
    }
}
