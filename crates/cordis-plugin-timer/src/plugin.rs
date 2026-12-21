//! 插件入口（API-28）：TimerPlugin::new(driver) 与 Plugin 实现。
//!
//! 方案 §8.1 第 1 步：apply 里把 TimerService 装到服务面（provide，服务名 timer），
//! driver.set_sink 接到本插件，并把「驱动 sink」注册成一条 effect。

use std::rc::Rc;

use cordis_core::{Context, CordisError, Disposer, Inject, LocalBoxFuture, Plugin};
use serde_json::Value;

use crate::driver::{ScheduleId, TimerDriver};
use crate::service::{TimerService, NAME, TIMER_KEY};

/// timer 插件：装上后提供 timer 服务（[`crate::TimerService`]），并把驱动 sink 接到本服务。
///
/// 时间只从注入的 [`TimerDriver`] 来（无配置项：配置里写不出驱动，方案 §9.3）。
pub struct TimerPlugin {
    driver: Rc<dyn TimerDriver>,
}

impl std::fmt::Debug for TimerPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TimerPlugin").field("name", &NAME).finish()
    }
}

impl TimerPlugin {
    /// 造插件：注入时间驱动。
    pub fn new(driver: Rc<dyn TimerDriver>) -> Self {
        Self { driver }
    }
}

impl Plugin for TimerPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        NAME
    }

    fn inject(&self) -> Inject {
        Inject::none()
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let service = TimerService::new(self.driver.clone(), ctx.logger(NAME));
            // 驱动 sink → 本服务：sink 持弱引用（driver → sink → service 的强环会让服务永远不释放）。
            let target = Rc::downgrade(&service);
            self.driver.clone().set_sink(Rc::new(move |id: ScheduleId| {
                if let Some(service) = target.upgrade() {
                    service.fire(id);
                }
            }));
            // 「驱动 sink」也是一条 effect（§8.1 第 1 步）：插件卸载时先断掉驱动回调，
            // 再把还挂着的调度按释放路径收干净。
            let driver = self.driver.clone();
            let owned = service.clone();
            ctx.effect("timer.sink", move |_scope| {
                Ok(Disposer::from_fn(move || {
                    driver.set_sink(Rc::new(|_: ScheduleId| {}));
                    owned.shutdown();
                }))
            })?;
            // 服务面（服务名 timer）；provide 自己就是一条 effect（随 fiber 释放退役）。
            ctx.provide(TIMER_KEY, service)?;
            Ok(())
        })
    }
}
