//! The worker's stable identity.

use std::path::Path;

use uuid::Uuid;

/// The worker id stored under `data_dir`, created on first start. Losing the file makes the
/// server see a new worker.
pub fn load_or_create_worker_id(data_dir: &Path) -> std::io::Result<String> {
    let path = data_dir.join("worker-id");
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let existing = existing.trim();
        if !existing.is_empty() {
            return Ok(existing.to_owned());
        }
    }
    std::fs::create_dir_all(data_dir)?;
    let id = format!("w_{}", Uuid::new_v4().simple());
    std::fs::write(&path, &id)?;
    Ok(id)
}
