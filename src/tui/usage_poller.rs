//! Background reader for the selected chat's token usage.
//!
//! A first read can cover tens of megabytes of transcript, so it must not run
//! on the render loop. Same shape as [`super::metrics_poller`].

use crate::session::usage::{ChatUsage, UsageReader};
use crate::session::Instance;
use crate::tui::worker::Worker;

pub struct UsageUpdate {
    pub instance_id: String,
    /// The conversation that was read, so totals from before a `/clear` are
    /// never shown for the one after it.
    pub agent_session_id: Option<String>,
    pub(crate) usage: Option<ChatUsage>,
}

pub struct UsagePoller {
    worker: Worker<Instance, UsageUpdate>,
}

impl UsagePoller {
    pub fn new() -> Self {
        let mut reader = UsageReader::default();
        Self {
            worker: Worker::spawn("aoe-usage-poller", move |inst: Instance| UsageUpdate {
                usage: reader.read(&inst),
                instance_id: inst.id,
                agent_session_id: inst.agent_session_id,
            }),
        }
    }

    /// Request the totals for `inst` (non-blocking).
    pub fn request_refresh(&self, inst: Instance) {
        self.worker.request(inst);
    }

    /// Try to receive a completed read without blocking. See
    /// [`Worker::try_recv`] for why `Disconnected` is surfaced.
    pub fn try_recv_updates(&self) -> Result<UsageUpdate, std::sync::mpsc::TryRecvError> {
        self.worker.try_recv()
    }

    #[cfg(test)]
    pub(crate) fn seeded_for_test(update: UsageUpdate) -> Self {
        Self {
            worker: Worker::seeded_for_test("aoe-usage-poller-test", update),
        }
    }
}

impl Default for UsagePoller {
    fn default() -> Self {
        Self::new()
    }
}
