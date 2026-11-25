use std::{
    fmt,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Mutex, PoisonError},
};

use crate::tasks::{AsyncTasks, unix_seconds};

/// The health that `GET /ping` reports to AgentCore Runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PingStatus {
    /// The agent is idle. The service may end an idle session.
    Healthy,
    /// The agent is working in the background. The service keeps the session.
    HealthyBusy,
}

impl PingStatus {
    /// The text of the status in the ping reply.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "Healthy",
            Self::HealthyBusy => "HealthyBusy",
        }
    }
}

impl fmt::Display for PingStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

pub(crate) type PingHandler = Arc<dyn Fn() -> PingStatus + Send + Sync>;

/// The status of the last ping and the time when it last changed.
#[derive(Clone)]
pub(crate) struct PingState {
    handler: Option<PingHandler>,
    tasks: AsyncTasks,
    last: Arc<Mutex<(PingStatus, u64)>>,
}

impl PingState {
    pub(crate) fn new(handler: Option<PingHandler>, tasks: AsyncTasks) -> Self {
        Self { handler, tasks, last: Arc::new(Mutex::new((PingStatus::Healthy, unix_seconds()))) }
    }

    /// The status now and the Unix time in seconds of its last change. The time
    /// must not move while the status stays the same: the service reads it to find
    /// out how long a session has been idle.
    pub(crate) fn current(&self) -> (PingStatus, u64) {
        // The custom handler is user code. It runs before the lock is taken.
        let custom = self.handler.as_ref().and_then(|handler| {
            catch_unwind(AssertUnwindSafe(|| handler()))
                .inspect_err(|_| tracing::warn!("the custom ping handler panicked, using the automatic status"))
                .ok()
        });
        let (status, tasks_changed) = match custom {
            Some(status) => (status, 0),
            None => {
                let (active, changed) = self.tasks.activity();
                (if active > 0 { PingStatus::HealthyBusy } else { PingStatus::Healthy }, changed)
            }
        };

        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if last.0 != status {
            *last = (status, unix_seconds());
        }
        // Work that started and ended between two pings changed the status twice.
        // No ping saw it, and the session was still not idle during that time.
        last.1 = last.1.max(tasks_changed);
        *last
    }
}
