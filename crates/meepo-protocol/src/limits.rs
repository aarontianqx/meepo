//! Size and timing limits that both ends of the worker channel apply identically.

/// Tool arguments, partial results and results are bounded to this many UTF-8 bytes.
pub const TOOL_PAYLOAD_BYTES: usize = 64 * 1024;

/// Smallest context window the worker can compact for: a summary chunk is a quarter of the window
/// and must hold at least 1,024 bytes.
pub const MIN_CONTEXT_WINDOW: u32 = 4096;

/// Per-message text limit before JSON encoding. Dispatch also checks the complete frame.
pub const MESSAGE_TEXT_BYTES: usize = 256 * 1024;

pub const TURN_ATTACHMENTS: usize = 32;

/// One WebSocket text frame.
pub const FRAME_BYTES: usize = 1024 * 1024;

/// `events.append` carries at most this many events per batch.
pub const EVENTS_BATCH_MAX: usize = 64;

/// `events.append` carries at most this many bytes of events per batch.
pub const EVENTS_BATCH_BYTES: usize = 256 * 1024;

/// A worker stops starting new model and tool steps beyond this many unacknowledged events.
pub const MAX_UNACKED_EVENTS: usize = 256;

/// A worker stops starting new model and tool steps beyond this many unacknowledged bytes.
pub const MAX_UNACKED_BYTES: usize = 1024 * 1024;

/// Entries of one `session.snapshot` page unless the worker asks for another size.
pub const SNAPSHOT_PAGE_DEFAULT: u32 = 50;

/// The most entries one `session.snapshot` page carries.
pub const SNAPSHOT_PAGE_MAX: u32 = 500;

/// Bytes of a transcript summary the server keeps.
pub const SUMMARY_BYTES: usize = 32 * 1024;

/// The most instruction markers a summary keeps, and the most bytes of one.
pub const MARKERS_MAX: usize = 256;
pub const MARKER_BYTES: usize = 2048;

/// Seconds between worker heartbeats unless the server says otherwise.
pub const HEARTBEAT_SECONDS: u32 = 15;

/// A run lease lasts this many heartbeat intervals.
pub const LEASE_HEARTBEATS: u32 = 3;

/// Seconds a request waits for its response before the connection is considered dead.
pub const REQUEST_TIMEOUT_SECONDS: u64 = 30;

/// Development peers must be built from the same revision and wire definitions.
pub const BUILD_ID: &str = env!("MEEPO_BUILD");

/// WebSocket subprotocol name of the worker channel.
pub const SUBPROTOCOL: &str = "meepo.worker";

/// Path of the worker channel.
pub const WORKER_CHANNEL_PATH: &str = "/ws/worker";

/// Path of the media endpoint, where a worker fetches the attachments of its turn over HTTP; the
/// frames of the worker channel are too small for them.
pub const WORKER_MEDIA_PATH: &str = "/worker/media";

/// Maximum raw bytes per inbound or outbound attachment.
pub const MEDIA_MAX_BYTES: usize = 10 * 1024 * 1024;
pub const MEDIA_UPLOAD_PATH: &str = "/worker/media/send";
