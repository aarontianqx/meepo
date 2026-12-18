//! Exchange attachments with the server while the run owns its lease.
use std::path::{Path, PathBuf};
use std::time::Duration;

use meepo_agent::Image;
use meepo_protocol::dispatch::{Attachment, MediaKind, MediaParams, UploadParams};
use meepo_protocol::limits::{MEDIA_UPLOAD_PATH, WORKER_MEDIA_PATH};
use meepo_protocol::tool::{ToolCallParams, ToolCallResult};
use meepo_tools::prepare_image;

use crate::attachment_file;

const MEDIA_TIMEOUT: Duration = Duration::from_secs(60);

const FAILED_NOTE: &str = "[图片下载失败]";
const NO_IMAGE_INPUT_NOTE: &str = "[图片：当前模型不支持图像输入]";

/// Exchanges attachments from the server's media endpoint with the worker's credentials.
pub struct MediaClient {
    http: reqwest::Client,
    url: String,
    upload_url: String,
    token: String,
    worker_id: String,
}

/// What a turn's attachments become: notes for the prompt and pictures for the model.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TurnMedia {
    /// One line per attachment, appended to the turn's text.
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
            http: reqwest::Client::builder().timeout(MEDIA_TIMEOUT).build()?,
            upload_url: format!("{}{MEDIA_UPLOAD_PATH}", base.trim_end_matches('/')),
            url: format!("{}{WORKER_MEDIA_PATH}", base.trim_end_matches('/')),
            token,
            worker_id,
        })
    }

    pub async fn send(
        &self,
        params: &ToolCallParams,
        dir: &Path,
    ) -> Result<ToolCallResult, String> {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct FileArgs {
            file_path: PathBuf,
            #[serde(default)]
            as_image: bool,
            target_chat_id: Option<String>,
        }
        let args: FileArgs = serde_json::from_value(params.args.clone())
            .map_err(|e| format!("Expected filePath and optional asImage and targetChatId: {e}"))?;
        let file_name = args
            .file_path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("Missing filename")?
            .to_owned();
        let query = UploadParams {
            worker_id: self.worker_id.clone(),
            run_id: params.run_id.clone(),
            dispatch_epoch: params.dispatch_epoch,
            idempotency_key: params.idempotency_key.clone(),
            kind: if args.as_image {
                MediaKind::Image
            } else {
                MediaKind::File
            },
            file_name,
            target_chat_id: args.target_chat_id,
        };
        let dir = dir.to_owned();
        let bytes =
            tokio::task::spawn_blocking(move || attachment_file::read(&dir, &args.file_path))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
        let request = || {
            self.http
                .post(&self.upload_url)
                .bearer_auth(&self.token)
                .query(&query)
                .body(bytes.clone())
                .send()
        };
        let response = match request().await {
            Ok(r) => r,
            Err(_) => request().await.map_err(|e| e.without_url().to_string())?,
        };
        let status = response.status();
        if !status.is_success() {
            let error = response
                .json::<serde_json::Value>()
                .await
                .unwrap_or_default();
            return Err(format!(
                "Attachment refused ({status}): {}",
                error["error"]["message"].as_str().unwrap_or_default()
            ));
        }
        response
            .json()
            .await
            .map_err(|e| e.without_url().to_string())
    }

    /// Downloads one attachment of the run; the error is a short reason for the log.
    async fn download(
        &self,
        run_id: &str,
        epoch: u32,
        attachment: &Attachment,
    ) -> Result<(Vec<u8>, String), String> {
        let params = MediaParams {
            worker_id: self.worker_id.clone(),
            run_id: run_id.to_owned(),
            dispatch_epoch: epoch,
            attachment: attachment.clone(),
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

    /// Files are available to tools even when the model cannot consume image parts.
    pub async fn attach(
        &self,
        run_id: &str,
        epoch: u32,
        attachments: &[Attachment],
        dir: &Path,
        image_input: bool,
    ) -> TurnMedia {
        let mut turn = TurnMedia::default();
        for attachment in attachments {
            if attachment.kind == MediaKind::Image && !image_input {
                turn.notes.push(NO_IMAGE_INPUT_NOTE.into());
                continue;
            }
            match self.original(run_id, epoch, attachment, dir).await {
                Ok(path) if attachment.kind == MediaKind::File => turn
                    .notes
                    .push(format!("[File original: {}]", path.display())),
                Ok(path) => {
                    let shown = tokio::task::spawn_blocking({
                        let path = dir.join(&path);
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
                            tracing::warn!(file_key = %attachment.file_key, %reason, "image not prepared");
                            turn.notes.push(FAILED_NOTE.to_owned());
                        }
                    }
                }
                Err(reason) => {
                    tracing::warn!(file_key = %attachment.file_key, %reason, "attachment not downloaded");
                    turn.notes.push(
                        if attachment.kind == MediaKind::Image {
                            FAILED_NOTE
                        } else {
                            "[文件下载失败]"
                        }
                        .to_owned(),
                    );
                }
            }
        }
        turn
    }

    async fn original(
        &self,
        run_id: &str,
        epoch: u32,
        attachment: &Attachment,
        dir: &Path,
    ) -> Result<PathBuf, String> {
        let (bytes, mime) = self.download(run_id, epoch, attachment).await?;
        let name = attachment
            .file_name
            .clone()
            .unwrap_or_else(|| format!("image.{}", extension_of(&mime)));
        let dir = dir.to_owned();
        let attachment = attachment.clone();
        tokio::task::spawn_blocking(move || attachment_file::save(&dir, &attachment, &name, &bytes))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())
    }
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

    #[tokio::test]
    async fn a_model_without_image_input_gets_notes_and_no_download() {
        let client = MediaClient::new("ws://127.0.0.1:1", "t".into(), "w".into()).unwrap();
        let image = Attachment {
            message_id: "om_1".into(),
            file_key: "k".into(),
            file_name: None,
            kind: MediaKind::Image,
        };
        let dir = tempfile::tempdir().unwrap();
        let turn = client.attach("r", 1, &[image], dir.path(), false).await;
        assert_eq!(turn.notes, [NO_IMAGE_INPUT_NOTE]);
        assert!(turn.images.is_empty());
    }

    #[tokio::test]
    async fn an_unreachable_server_leaves_a_note_and_the_turn_goes_on() {
        let client = MediaClient::new("ws://127.0.0.1:1", "t".into(), "w".into()).unwrap();
        let image = Attachment {
            message_id: "om_1".into(),
            file_key: "k".into(),
            file_name: None,
            kind: MediaKind::Image,
        };
        let dir = tempfile::tempdir().unwrap();
        let turn = client.attach("r", 1, &[image], dir.path(), true).await;
        assert_eq!(turn.notes, [FAILED_NOTE]);
    }
}
