//! Images of a chat turn: downloaded from the server (which holds the platform credentials),
//! kept as originals in the session directory, and shown to the model downscaled.

use std::path::{Path, PathBuf};
use std::time::Duration;

use meepo_agent::Image;
use meepo_protocol::dispatch::{ImageReference, MediaParams};
use meepo_protocol::limits::WORKER_MEDIA_PATH;
use meepo_tools::prepare_image;

const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);

const FAILED_NOTE: &str = "[图片下载失败]";
const NO_IMAGE_INPUT_NOTE: &str = "[图片：当前模型不支持图像输入]";

/// Fetches images from the server's media endpoint with the worker's credentials.
pub struct MediaClient {
    http: reqwest::Client,
    url: String,
    token: String,
    worker_id: String,
}

/// What a turn's images become: notes for the prompt and pictures for the model.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TurnImages {
    /// One line per image, appended to the turn's text.
    pub notes: Vec<String>,
    pub images: Vec<Image>,
}

impl MediaClient {
    /// `server_url` is the worker channel's base (`ws://host:port`); the endpoint lives on the
    /// same host over HTTP.
    pub fn new(
        server_url: &str,
        token: String,
        worker_id: String,
    ) -> Result<MediaClient, reqwest::Error> {
        let base = server_url
            .strip_prefix("wss://")
            .map(|rest| format!("https://{rest}"))
            .or_else(|| {
                server_url
                    .strip_prefix("ws://")
                    .map(|rest| format!("http://{rest}"))
            })
            .unwrap_or_else(|| server_url.to_owned());
        Ok(MediaClient {
            http: reqwest::Client::builder()
                .timeout(DOWNLOAD_TIMEOUT)
                .build()?,
            url: format!("{}{WORKER_MEDIA_PATH}", base.trim_end_matches('/')),
            token,
            worker_id,
        })
    }

    /// Downloads one image of the run; the error is a short reason for the log.
    async fn download(
        &self,
        run_id: &str,
        epoch: u32,
        image: &ImageReference,
    ) -> Result<(Vec<u8>, String), String> {
        let params = MediaParams {
            worker_id: self.worker_id.clone(),
            run_id: run_id.to_owned(),
            dispatch_epoch: epoch,
            image: image.clone(),
        };
        let response = self
            .http
            .post(&self.url)
            .bearer_auth(&self.token)
            .json(&params)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            return Err(format!("the server answered {}", response.status()));
        }
        let mime = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_owned();
        let bytes = response.bytes().await.map_err(|error| error.to_string())?;
        Ok((bytes.to_vec(), mime))
    }

    /// Fetches and prepares the images of a turn. A model without image input gets notes only,
    /// and an image that cannot be fetched or decoded becomes a note: the turn goes on.
    pub async fn attach(
        &self,
        run_id: &str,
        epoch: u32,
        images: &[ImageReference],
        dir: &Path,
        image_input: bool,
    ) -> TurnImages {
        let mut turn = TurnImages::default();
        if images.is_empty() {
            return turn;
        }
        if !image_input {
            turn.notes = images
                .iter()
                .map(|_| NO_IMAGE_INPUT_NOTE.to_owned())
                .collect();
            return turn;
        }
        for image in images {
            match self.original(run_id, epoch, image, dir).await {
                Ok(path) => {
                    let shown = tokio::task::spawn_blocking({
                        let path = path.clone();
                        move || prepare_image(&path)
                    })
                    .await
                    .map_err(|error| error.to_string())
                    .and_then(|prepared| prepared);
                    match shown {
                        Ok(prepared) => {
                            turn.images.push(Image {
                                mime: prepared.mime.to_owned(),
                                data: prepared.data,
                            });
                            turn.notes
                                .push(format!("[Image original: {}]", path.display()));
                        }
                        Err(reason) => {
                            tracing::warn!(file_key = %image.file_key, %reason, "image not prepared");
                            turn.notes.push(FAILED_NOTE.to_owned());
                        }
                    }
                }
                Err(reason) => {
                    tracing::warn!(file_key = %image.file_key, %reason, "image not downloaded");
                    turn.notes.push(FAILED_NOTE.to_owned());
                }
            }
        }
        turn
    }

    /// The original in the session directory, downloaded unless an earlier attempt kept it.
    async fn original(
        &self,
        run_id: &str,
        epoch: u32,
        image: &ImageReference,
        dir: &Path,
    ) -> Result<PathBuf, String> {
        let base = format!(
            "{}-{}",
            safe_name(&image.message_id),
            safe_name(&image.file_key)
        );
        let folder = dir.join("attachments");
        if let Some(existing) = find_cached(&folder, &base) {
            return Ok(existing);
        }
        let (bytes, mime) = self.download(run_id, epoch, image).await?;
        tokio::fs::create_dir_all(&folder)
            .await
            .map_err(|error| error.to_string())?;
        let path = folder.join(format!("{base}.{}", extension_of(&mime)));
        tokio::fs::write(&path, bytes)
            .await
            .map_err(|error| error.to_string())?;
        Ok(path)
    }
}

/// Platform ids become file names, so anything outside a safe alphabet is replaced.
fn safe_name(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn extension_of(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/jpeg" | "image/jpg" => "jpg",
        _ => "img",
    }
}

fn find_cached(folder: &Path, base: &str) -> Option<PathBuf> {
    std::fs::read_dir(folder)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_stem()
                .is_some_and(|stem| stem.to_string_lossy() == base)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_endpoint_follows_the_workers_server_url() {
        let plain = MediaClient::new("ws://host:8080/", "t".into(), "w".into()).unwrap();
        assert_eq!(plain.url, "http://host:8080/worker/media");
        let secure = MediaClient::new("wss://host", "t".into(), "w".into()).unwrap();
        assert_eq!(secure.url, "https://host/worker/media");
    }

    #[test]
    fn platform_ids_become_safe_file_names() {
        assert_eq!(safe_name("img_v3/../x y"), "img_v3____x_y");
    }

    #[tokio::test]
    async fn a_model_without_image_input_gets_notes_and_no_download() {
        let client = MediaClient::new("ws://127.0.0.1:1", "t".into(), "w".into()).unwrap();
        let image = ImageReference {
            message_id: "om_1".into(),
            file_key: "k".into(),
            mime_type: None,
            size_bytes: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let turn = client.attach("r", 1, &[image], dir.path(), false).await;
        assert_eq!(turn.notes, [NO_IMAGE_INPUT_NOTE]);
        assert!(turn.images.is_empty());
    }

    #[tokio::test]
    async fn an_unreachable_server_leaves_a_note_and_the_turn_goes_on() {
        let client = MediaClient::new("ws://127.0.0.1:1", "t".into(), "w".into()).unwrap();
        let image = ImageReference {
            message_id: "om_1".into(),
            file_key: "k".into(),
            mime_type: None,
            size_bytes: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let turn = client.attach("r", 1, &[image], dir.path(), true).await;
        assert_eq!(turn.notes, [FAILED_NOTE]);
    }
}
