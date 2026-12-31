//! Shared handles every handler and loop works with.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use meepo_core::Clock;
use meepo_server_domain::{
    Authenticator, ConsoleApi, Housekeeping, LiveBus, MediaService, ScheduleService, WorkerApi,
    WorkerLink,
};
use tokio::sync::Notify;

use crate::console::stream::StreamGrants;
use crate::hub::Hub;

/// The services the handlers call, built once at startup.
pub struct Services {
    pub access: Arc<meepo_server_domain::access::Access>,
    pub console: Arc<ConsoleApi>,
    pub worker_api: Arc<WorkerApi>,
    pub media: Arc<MediaService>,
    pub schedules: Arc<ScheduleService>,
    pub housekeeping: Arc<Housekeeping>,
    pub authenticator: Arc<dyn Authenticator>,
    pub readiness: Arc<dyn meepo_server_domain::Readiness>,
}

/// The composition of the server's services, built once at startup.
pub struct AppState {
    pub access: Arc<meepo_server_domain::access::Access>,
    pub console: Arc<ConsoleApi>,
    pub worker_api: Arc<WorkerApi>,
    pub media: Arc<MediaService>,
    pub schedules: Arc<ScheduleService>,
    pub housekeeping: Arc<Housekeeping>,
    pub authenticator: Arc<dyn Authenticator>,
    pub readiness: Arc<dyn meepo_server_domain::Readiness>,
    pub clock: Arc<dyn Clock>,
    /// The built console SPA to serve at `/`, when present.
    pub console_dist: Option<PathBuf>,
    /// Streaming text deltas of the runs workers report, for the chat cards.
    pub live: LiveBus,
    pub(crate) hub: Hub,
    pub(crate) grants: StreamGrants,
    pub(crate) started: Instant,
    /// Wakes the dispatch loop when work may have become dispatchable.
    pub(crate) wake: Arc<Notify>,
}

impl AppState {
    pub fn new(
        services: Services,
        wake: Arc<Notify>,
        clock: Arc<dyn Clock>,
        console_dist: Option<PathBuf>,
    ) -> Arc<AppState> {
        let Services {
            access,
            console,
            worker_api,
            media,
            schedules,
            housekeeping,
            authenticator,
            readiness,
        } = services;
        Arc::new(AppState {
            access,
            console,
            worker_api,
            media,
            schedules,
            housekeeping,
            authenticator,
            readiness,
            clock,
            console_dist,
            live: LiveBus::default(),
            hub: Hub::default(),
            grants: StreamGrants::default(),
            started: Instant::now(),
            wake,
        })
    }
}

impl AppState {
    /// The worker transport as the chat adapters use it.
    pub fn link(self: &Arc<Self>) -> Arc<dyn WorkerLink> {
        self.clone()
    }
}
