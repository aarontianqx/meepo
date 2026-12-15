//! Identifier generation.

use uuid::Uuid;

/// A new random identifier such as `run_3f2a…`; the prefix names the entity kind.
pub fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", Uuid::new_v4().simple())
}
