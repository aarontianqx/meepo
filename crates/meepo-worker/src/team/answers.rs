//! Immutable handoffs are separate from model history. Opening a session loads only previews.
use super::*;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;

const PREVIEW: usize = 512;
const PAGE: usize = 24 * 1024;
const BATCH: usize = 48 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Answer {
    pub through: u64,
    pub status: String,
    pub outcome: ChildOutcome,
    preview: String,
    bytes: usize,
}

fn split_report(text: &str) -> (ChildOutcome, &str) {
    let Some((line, body)) = text.split_once('\n') else {
        return (ChildOutcome::Unknown, text);
    };
    let outcome = match line.trim() {
        "OUTCOME done" => ChildOutcome::Done,
        "OUTCOME partial" => ChildOutcome::Partial,
        "OUTCOME blocked" => ChildOutcome::Blocked,
        _ => return (ChildOutcome::Unknown, text),
    };
    (outcome, body)
}

impl Record {
    pub(super) fn finish(&mut self, root: &Path, through: u64, status: &str, text: &str) {
        if through <= self.through() {
            return;
        }
        let (outcome, body) = if status == "completed" {
            split_report(text)
        } else {
            (ChildOutcome::Unknown, text)
        };
        let mut answer = Answer {
            through,
            status: status.into(),
            outcome,
            preview: clip(body, PREVIEW),
            bytes: body.len(),
        };
        if body.len() > PREVIEW && answer.store(root, &self.id, body).is_err() {
            answer.status = "failed".into();
            answer.outcome = ChildOutcome::Unknown;
            answer.preview =
                "Could not store the agent report. Verify effects before retrying.".into();
            answer.bytes = answer.preview.len();
        }
        self.answers.push(answer);
    }
}

impl Answer {
    fn path(&self, root: &Path, id: &str) -> PathBuf {
        root.join(format!("{id}.{}.answer", self.through))
    }

    fn store(&self, root: &Path, id: &str, body: &str) -> std::io::Result<()> {
        let path = self.path(root, id);
        let tmp = path.with_extension("answer.tmp");
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let saved = file
            .write_all(body.as_bytes())
            .and_then(|()| std::fs::rename(&tmp, path));
        if saved.is_err() {
            let _ = std::fs::remove_file(tmp);
        }
        saved
    }

    fn read(&self, root: &Path, id: &str, offset: usize) -> Result<String> {
        if offset > self.bytes {
            return Err("Offset exceeds report size".into());
        }
        if self.preview.len() == self.bytes {
            return self
                .preview
                .get(offset..)
                .map(str::to_owned)
                .ok_or("Invalid UTF-8 offset".into());
        }
        let read = || -> std::io::Result<Vec<u8>> {
            let mut file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
                .open(self.path(root, id))?;
            if file.metadata()?.len() != self.bytes as u64 {
                return Err(std::io::Error::other("Report length changed"));
            }
            file.seek(SeekFrom::Start(offset as u64))?;
            let mut bytes = vec![0; PAGE.min(self.bytes - offset)];
            file.read_exact(&mut bytes)?;
            Ok(bytes)
        };
        let bytes =
            read().map_err(|_| "Report unavailable. Request a new report from the agent.")?;
        match std::str::from_utf8(&bytes) {
            Ok(text) => Ok(text.into()),
            Err(e) if e.error_len().is_none() && offset + bytes.len() < self.bytes => {
                Ok(String::from_utf8_lossy(&bytes[..e.valid_up_to()]).into_owned())
            }
            Err(_) => Err("Invalid UTF-8 offset or damaged report".into()),
        }
    }

    pub(super) fn page(&self, root: &Path, id: &str, offset: usize) -> Result<Value> {
        Ok(self.result(offset, &self.read(root, id, offset)?))
    }

    pub(super) fn preview(&self) -> Value {
        self.result(0, &self.preview)
    }

    fn result(&self, offset: usize, summary: &str) -> Value {
        let mut result = json!({"through":self.through,"status":self.status,"outcome":self.outcome,
            "offset":offset,"totalBytes":self.bytes,"summary":summary});
        continuation(&mut result);
        result
    }
}

fn continuation(result: &mut Value) {
    let next = result["offset"].as_u64().unwrap_or_default()
        + result["summary"].as_str().map_or(0, str::len) as u64;
    let more = next < result["totalBytes"].as_u64().unwrap_or_default();
    result["truncated"] = json!(more);
    if more {
        result["nextOffset"] = json!(next);
    }
}

/// Count JSON escaping too. Shrink the longest serialized report first, never drop a status.
pub(super) fn bounded(mut response: Value) -> Value {
    let mut size = response.to_string().len();
    let Some(items) = response["items"].as_array_mut() else {
        return response;
    };
    let mut lengths: Vec<_> = items
        .iter()
        .map(|i| i["result"]["summary"].to_string().len())
        .collect();
    while size > BATCH {
        let Some((index, len)) = lengths.iter_mut().enumerate().max_by_key(|(_, len)| **len) else {
            break;
        };
        let result = &mut items[index]["result"];
        let Some(summary) = result["summary"].as_str() else {
            break;
        };
        if summary.len() < 8 {
            break;
        }
        let shorter = clip(summary, summary.len() / 2);
        let prior = result.to_string().len();
        result["summary"] = json!(shorter);
        continuation(result);
        *len = result["summary"].to_string().len();
        size = size - prior + result.to_string().len();
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    fn record() -> Record {
        Record {
            id: "test".into(),
            profile: Profile::Explore,
            web: Web::Off,
            goal: String::new(),
            scope: String::new(),
            accepted: 2,
            answers: vec![],
            closed: false,
        }
    }

    #[test]
    fn closed_reports_page_without_loss_and_keep_outcomes_separate() {
        let root = tempfile::tempdir().unwrap();
        let mut agent = record();
        let body = "界🙂x\n".repeat(7100);
        agent.finish(
            root.path(),
            1,
            "completed",
            &format!("OUTCOME partial\n{body}"),
        );
        agent.finish(root.path(), 2, "completed", "OUTCOME blocked\nmissing file");
        agent.closed = true;
        agent.save(root.path()).unwrap();
        let agent: Record =
            serde_json::from_slice(&std::fs::read(root.path().join("test.json")).unwrap()).unwrap();
        let a = &agent.answers[0];
        assert_eq!(a.outcome, ChildOutcome::Partial);
        assert_eq!(agent.answers[1].outcome, ChildOutcome::Blocked);
        assert!(a.read(root.path(), "test", 1).is_err());
        assert!(a.read(root.path(), "test", body.len() + 1).is_err());
        let mut out = String::new();
        loop {
            let result = a.page(root.path(), "test", out.len()).unwrap();
            out.push_str(result["summary"].as_str().unwrap());
            if !result["truncated"].as_bool().unwrap() {
                break;
            }
            assert_eq!(result["nextOffset"], out.len());
        }
        assert_eq!(out, body);
        assert_eq!(
            split_report("blocked by something").0,
            ChildOutcome::Unknown
        );
        assert_eq!(split_report("OUTCOME done\nchecked").0, ChildOutcome::Done);
    }

    #[test]
    fn batch_preserves_all_cursors_even_with_heavy_escaping() {
        let text = "界\0\"".repeat(4800);
        let items:Vec<_> = (1..=32).map(|seq|json!({"targetSeq":seq,"result":{"status":"completed","summary":text,"offset":17,"totalBytes":17+text.len()}})).collect();
        let response = bounded(json!({"items":items}));
        assert!(response.to_string().len() <= BATCH);
        for (n, item) in response["items"].as_array().unwrap().iter().enumerate() {
            let result = &item["result"];
            assert_eq!(item["targetSeq"], n + 1);
            assert_eq!(result["status"], "completed");
            let kept = result["summary"].as_str().unwrap();
            assert!(!kept.is_empty() && text.starts_with(kept));
            assert_eq!(result["nextOffset"], 17 + kept.len());
        }
    }
}
