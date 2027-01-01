//! The slice of the Feishu OpenAPI this channel uses: tenant tokens, messages, cards (CardKit)
//! and a few lookups.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use thiserror::Error;

use crate::forward::MessageDetail;
use crate::listing::ListedMessage;

/// Where the OpenAPI lives and which app calls it.
#[derive(Clone)]
pub struct FeishuConfig {
    pub app_id: String,
    pub app_secret: String,
    /// `https://open.feishu.cn` unless a test points it elsewhere.
    pub base_url: String,
}

impl std::fmt::Debug for FeishuConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FeishuConfig")
            .field("app_id", &self.app_id)
            .field("app_secret", &"<redacted>")
            .field("base_url", &self.base_url)
            .finish()
    }
}

pub const FEISHU_BASE_URL: &str = "https://open.feishu.cn";

#[derive(Debug, Error)]
pub enum ApiError {
    #[error("{what}: {source}")]
    Http {
        what: &'static str,
        source: reqwest::Error,
    },
    #[error("{what} failed: {code} {msg}")]
    Rejected {
        what: &'static str,
        code: i64,
        msg: String,
    },
    #[error("{what} returned an unexpected body")]
    Shape { what: &'static str },
    #[error("{what} is larger than {max_bytes} bytes")]
    TooLarge {
        what: &'static str,
        max_bytes: usize,
    },
}

impl ApiError {
    pub(crate) fn permanent_target(&self) -> bool {
        matches!(self.code(), Some(230011))
    }

    /// The platform's error code, when the call was rejected.
    pub fn code(&self) -> Option<i64> {
        match self {
            ApiError::Rejected { code, .. } => Some(*code),
            _ => None,
        }
    }
}

/// A message the app sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    pub message_id: String,
    /// Set when the message lives in a thread.
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ReplyOptions {
    pub in_thread: bool,
    /// The platform sends at most one message per uuid within an hour.
    pub uuid: Option<String>,
}

/// Which card a lookup of an earlier reply accepts.
#[derive(Debug, Clone, Copy)]
pub enum CardMatch<'a> {
    /// The reply that shows this card entity.
    Entity(&'a str),
    /// Any card replying to this parent message.
    ReplyToParent(&'a str),
}

/// What a lookup of an earlier reply matches on.
pub struct ReplyQuery<'a> {
    pub chat_id: &'a str,
    pub thread_id: Option<&'a str>,
    /// Epoch ms the send may have started at.
    pub since: i64,
    pub card: CardMatch<'a>,
}

/// A card reply found by [`FeishuApi::find_card_reply`], with the card entity it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundCard {
    pub sent: Sent,
    pub card_id: String,
}

/// Where a listing reads from.
#[derive(Debug, Clone, Copy)]
pub enum Container<'a> {
    Chat(&'a str),
    Thread(&'a str),
}

/// What a message listing asks for. A thread listing ignores the time bounds.
#[derive(Debug, Clone, Copy)]
pub struct ListQuery<'a> {
    pub container: Container<'a>,
    /// Epoch ms, inclusive; the platform resolves it to seconds.
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
    /// Take the newest messages first when the listing is longer than `limit`.
    pub newest_first: bool,
    pub limit: usize,
}

/// A listing, oldest message first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    pub messages: Vec<ListedMessage>,
    /// More messages matched than were read.
    pub more: bool,
}

const LIST_PAGE_SIZE: usize = 50;
const TOKEN_MARGIN: Duration = Duration::from_secs(120);
const NAME_TTL: Duration = Duration::from_secs(3600);
const NAME_MISS_TTL: Duration = Duration::from_secs(300);
const INVALID_TOKEN_CODES: [i64; 3] = [99_991_663, 99_991_661, 99_991_668];

/// A Feishu OpenAPI client for one app.
pub struct FeishuApi {
    requests: std::sync::Arc<tokio::sync::Semaphore>,
    next: tokio::sync::Mutex<tokio::time::Instant>,
    config: FeishuConfig,
    http: reqwest::Client,
    token: tokio::sync::Mutex<Option<(String, Instant)>>,
    user_names: Mutex<HashMap<String, (String, Instant)>>,
    chat_names: Mutex<HashMap<String, String>>,
}

impl FeishuApi {
    pub fn new(config: FeishuConfig) -> Result<FeishuApi, reqwest::Error> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()?;
        Ok(FeishuApi {
            requests: std::sync::Arc::new(tokio::sync::Semaphore::new(8)),
            next: tokio::sync::Mutex::new(tokio::time::Instant::now()),
            config,
            http,
            token: tokio::sync::Mutex::new(None),
            user_names: Mutex::new(HashMap::new()),
            chat_names: Mutex::new(HashMap::new()),
        })
    }

    pub fn config(&self) -> &FeishuConfig {
        &self.config
    }

    /// The bot's own open id, used to recognize mentions of it.
    pub async fn bot_open_id(&self) -> Result<String, ApiError> {
        const WHAT: &str = "bot info";
        let body = self
            .call(WHAT, Method::GET, "/open-apis/bot/v3/info", None)
            .await?;
        body.pointer("/bot/open_id")
            .or_else(|| body.pointer("/data/bot/open_id"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or(ApiError::Shape { what: WHAT })
    }

    pub async fn reply_text(
        &self,
        message_id: &str,
        text: &str,
        options: &ReplyOptions,
    ) -> Result<Sent, ApiError> {
        let body = json!({
            "msg_type": "text",
            "content": json!({ "text": text }).to_string(),
            "reply_in_thread": options.in_thread,
            "uuid": options.uuid,
        });
        self.reply("reply a text", message_id, body).await
    }

    pub async fn post_card(
        &self,
        target: &meepo_server_domain::PostTarget,
        card_id: &str,
        uuid: &str,
    ) -> Result<Sent, ApiError> {
        if let Some(anchor) = &target.anchor_message_id {
            return self
                .reply_card(
                    anchor,
                    card_id,
                    &ReplyOptions {
                        in_thread: target.in_thread,
                        uuid: Some(uuid.to_owned()),
                    },
                )
                .await;
        }
        let body = json!({
            "receive_id": target.chat_id,
            "msg_type": "interactive",
            "content": json!({ "type": "card", "data": { "card_id": card_id } }).to_string(),
            "uuid": uuid,
        });
        let data = self
            .call(
                "send a card",
                Method::POST,
                "/open-apis/im/v1/messages?receive_id_type=chat_id",
                Some(body),
            )
            .await?;
        sent_of("send a card", &data)
    }

    pub async fn reply_card(
        &self,
        message_id: &str,
        card_id: &str,
        options: &ReplyOptions,
    ) -> Result<Sent, ApiError> {
        let body = json!({
            "msg_type": "interactive",
            "content": json!({ "type": "card", "data": { "card_id": card_id } }).to_string(),
            "reply_in_thread": options.in_thread,
            "uuid": options.uuid,
        });
        self.reply("reply a card", message_id, body).await
    }

    async fn reply(
        &self,
        what: &'static str,
        message_id: &str,
        body: Value,
    ) -> Result<Sent, ApiError> {
        let path = format!("/open-apis/im/v1/messages/{message_id}/reply");
        let data = self.call(what, Method::POST, &path, Some(body)).await?;
        sent_of(what, &data)
    }

    /// Creates a card entity from CardKit JSON; returns its id.
    pub async fn create_card(&self, card_json: &str) -> Result<String, ApiError> {
        const WHAT: &str = "create a card";
        let body = json!({ "type": "card_json", "data": card_json });
        let data = self
            .call(
                WHAT,
                Method::POST,
                "/open-apis/cardkit/v1/cards",
                Some(body),
            )
            .await?;
        data.pointer("/data/card_id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or(ApiError::Shape { what: WHAT })
    }

    /// Replaces the card's content. `sequence` must grow with every call on the card.
    pub async fn update_card(
        &self,
        card_id: &str,
        card_json: &str,
        sequence: u32,
        uuid: &str,
    ) -> Result<(), ApiError> {
        let body = json!({
            "card": { "type": "card_json", "data": card_json },
            "sequence": sequence,
            "uuid": uuid,
        });
        let path = format!("/open-apis/cardkit/v1/cards/{card_id}");
        self.call("update a card", Method::PUT, &path, Some(body))
            .await?;
        Ok(())
    }

    pub async fn update_card_settings(
        &self,
        card_id: &str,
        settings_json: &str,
        sequence: u32,
    ) -> Result<(), ApiError> {
        let body = json!({ "settings": settings_json, "sequence": sequence });
        let path = format!("/open-apis/cardkit/v1/cards/{card_id}/settings");
        self.call("update card settings", Method::PATCH, &path, Some(body))
            .await?;
        Ok(())
    }

    /// The card reply this app already sent, after a send whose outcome is unknown.
    pub async fn find_card_reply(
        &self,
        query: &ReplyQuery<'_>,
    ) -> Result<Option<FoundCard>, ApiError> {
        const WHAT: &str = "list replies";
        let (container_type, container) = match query.thread_id {
            Some(thread) => ("thread", thread),
            None => ("chat", query.chat_id),
        };
        let mut page_token: Option<String> = None;
        loop {
            let mut path = format!(
                "/open-apis/im/v1/messages?container_id_type={container_type}&container_id={container}&start_time={}&sort_type=ByCreateTimeAsc&page_size=50",
                query.since / 1000 - 60
            );
            if let Some(token) = &page_token {
                path.push_str(&format!("&page_token={token}"));
            }
            let data = self.call(WHAT, Method::GET, &path, None).await?;
            let items = data
                .pointer("/data/items")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default();
            for item in items {
                let from_app = item.pointer("/sender/sender_type").and_then(Value::as_str)
                    == Some("app")
                    && item.pointer("/sender/id").and_then(Value::as_str)
                        == Some(self.config.app_id.as_str());
                let is_card = item.get("msg_type").and_then(Value::as_str) == Some("interactive");
                let message_id = item.get("message_id").and_then(Value::as_str);
                let deleted = item
                    .get("deleted")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let (Some(message_id), true) = (message_id, from_app && is_card && !deleted) else {
                    continue;
                };
                if let CardMatch::ReplyToParent(parent) = query.card
                    && item.get("parent_id").and_then(Value::as_str) != Some(parent)
                {
                    continue;
                }
                let Some(card_id) = self.card_of_message(message_id).await? else {
                    continue;
                };
                let wanted = match query.card {
                    CardMatch::Entity(id) => id == card_id,
                    CardMatch::ReplyToParent(_) => true,
                };
                if wanted {
                    return Ok(Some(FoundCard {
                        sent: Sent {
                            message_id: message_id.to_owned(),
                            thread_id: item
                                .get("thread_id")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                        },
                        card_id,
                    }));
                }
            }
            let more = data.pointer("/data/has_more").and_then(Value::as_bool) == Some(true);
            page_token = data
                .pointer("/data/page_token")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if !more || page_token.is_none() {
                return Ok(None);
            }
        }
    }

    /// The card entity a message shows, when it shows one.
    pub async fn card_of_message(&self, message_id: &str) -> Result<Option<String>, ApiError> {
        let body = json!({ "message_id": message_id });
        let data = self
            .call(
                "convert a message id",
                Method::POST,
                "/open-apis/cardkit/v1/cards/id_convert",
                Some(body),
            )
            .await?;
        Ok(data
            .pointer("/data/card_id")
            .and_then(Value::as_str)
            .map(str::to_owned))
    }

    /// The default card projection omits table cells and rich links.
    pub(crate) async fn get_message(
        &self,
        message_id: &str,
    ) -> Result<Option<MessageDetail>, ApiError> {
        let path = format!(
            "/open-apis/im/v1/messages/{message_id}?card_msg_content_type=raw_card_content"
        );
        let data = self.call("get a message", Method::GET, &path, None).await?;
        Ok(data
            .pointer("/data/items")
            .and_then(Value::as_array)
            .and_then(|items| MessageDetail::from_items(message_id, items)))
    }

    /// Reads up to `query.limit` messages, returned oldest first.
    pub async fn list_messages(&self, query: &ListQuery<'_>) -> Result<Listing, ApiError> {
        const WHAT: &str = "list messages";
        let (kind, id) = match query.container {
            Container::Chat(id) => ("chat", id),
            Container::Thread(id) => ("thread", id),
        };
        let order = if query.newest_first {
            "ByCreateTimeDesc"
        } else {
            "ByCreateTimeAsc"
        };
        let mut base = format!(
            "/open-apis/im/v1/messages?container_id_type={kind}&container_id={id}\
             &sort_type={order}&page_size={LIST_PAGE_SIZE}"
        );
        if matches!(query.container, Container::Chat(_)) {
            if let Some(start) = query.start_ms {
                base.push_str(&format!("&start_time={}", start.div_euclid(1000)));
            }
            if let Some(end) = query.end_ms {
                base.push_str(&format!("&end_time={}", end.div_euclid(1000)));
            }
        }
        let mut messages: Vec<ListedMessage> = Vec::new();
        let mut page_token: Option<String> = None;
        let mut more: bool;
        loop {
            let mut path = base.clone();
            if let Some(token) = &page_token {
                path.push_str(&format!("&page_token={token}"));
            }
            let data = self.call(WHAT, Method::GET, &path, None).await?;
            let items = data
                .pointer("/data/items")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default();
            messages.extend(items.iter().filter_map(ListedMessage::from_item));
            more = data.pointer("/data/has_more").and_then(Value::as_bool) == Some(true);
            page_token = data
                .pointer("/data/page_token")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if messages.len() >= query.limit || !more || page_token.is_none() {
                break;
            }
        }
        if messages.len() > query.limit {
            messages.truncate(query.limit);
            more = true;
        }
        if query.newest_first {
            messages.reverse();
        }
        Ok(Listing { messages, more })
    }

    /// Posts a text message into a chat's main stream.
    pub async fn send_text(&self, chat_id: &str, text: &str, uuid: &str) -> Result<Sent, ApiError> {
        let body = json!({
            "receive_id": chat_id,
            "msg_type": "text",
            "content": json!({ "text": text }).to_string(),
            "uuid": uuid,
        });
        let data = self
            .call(
                "send a text",
                Method::POST,
                "/open-apis/im/v1/messages?receive_id_type=chat_id",
                Some(body),
            )
            .await?;
        sent_of("send a text", &data)
    }

    pub async fn send_media(
        &self,
        target: &meepo_server_domain::PostTarget,
        upload: meepo_server_domain::Upload,
        uuid: &str,
    ) -> Result<Sent, ApiError> {
        use meepo_protocol::dispatch::MediaKind;
        use reqwest::multipart::{Form, Part};
        const WHAT: &str = "upload attachment";
        let kind = upload.kind.as_str();
        let key_name = format!("{kind}_key");
        let path = format!("/open-apis/im/v1/{kind}s");
        let reply = self
            .authorized(WHAT, Method::POST, &path, |request| {
                let form = match upload.kind {
                    MediaKind::Image => Form::new().text("image_type", "message"),
                    MediaKind::File => Form::new()
                        .text("file_type", "stream")
                        .text("file_name", upload.file_name.clone()),
                };
                request.multipart(form.part(
                    kind,
                    Part::bytes(upload.bytes.clone()).file_name(upload.file_name.clone()),
                ))
            })
            .await?;
        let key = reply["data"][&key_name]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(ApiError::Shape { what: WHAT })?;
        let mut body =
            json!({"msg_type":kind,"content":json!({(key_name):key}).to_string(),"uuid":uuid});
        let what = "send attachment";
        if let Some(anchor) = &target.anchor_message_id {
            body["reply_in_thread"] = json!(target.in_thread);
            return self.reply(what, anchor, body).await;
        }
        body["receive_id"] = json!(target.chat_id);
        let data = self
            .call(
                what,
                Method::POST,
                "/open-apis/im/v1/messages?receive_id_type=chat_id",
                Some(body),
            )
            .await?;
        sent_of(what, &data)
    }

    pub async fn download_media(
        &self,
        attachment: &meepo_protocol::dispatch::Attachment,
        max_bytes: usize,
    ) -> Result<
        (
            futures::stream::BoxStream<'static, Result<Vec<u8>, std::io::Error>>,
            String,
        ),
        ApiError,
    > {
        const WHAT: &str = "download attachment";
        let path = format!(
            "/open-apis/im/v1/messages/{}/resources/{}?type={}",
            attachment.message_id,
            attachment.file_key,
            attachment.kind.as_str()
        );
        let http = |source| ApiError::Http { what: WHAT, source };
        for attempt in 0..2 {
            let token = self.tenant_token(attempt > 0).await?;
            let permit = self.permit(WHAT).await?;
            let mut response = self
                .http
                .get(format!("{}{path}", self.config.base_url))
                .bearer_auth(token)
                .send()
                .await
                .map_err(http)?;
            let mime = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.split(';').next())
                .map(|value| value.trim().to_ascii_lowercase())
                .unwrap_or_default();
            if response
                .content_length()
                .is_some_and(|n| n > max_bytes as u64)
            {
                return Err(ApiError::TooLarge {
                    what: WHAT,
                    max_bytes,
                });
            }
            // Inspect only a bounded error envelope, then keep downstream backpressure.
            let mut bytes = Vec::new();
            if !response.status().is_success()
                || (mime == "application/json"
                    && !response
                        .headers()
                        .contains_key(reqwest::header::CONTENT_DISPOSITION))
            {
                while bytes.len() < 8192 {
                    let Some(chunk) = response.chunk().await.map_err(http)? else {
                        break;
                    };
                    if bytes.len() + chunk.len() > max_bytes {
                        return Err(ApiError::TooLarge {
                            what: WHAT,
                            max_bytes,
                        });
                    }
                    bytes.extend_from_slice(&chunk);
                }
            }
            if !response.status().is_success()
                || (mime == "application/json"
                    && !response
                        .headers()
                        .contains_key(reqwest::header::CONTENT_DISPOSITION)
                    && serde_json::from_slice::<Value>(&bytes).is_ok_and(|v| {
                        v["code"].as_i64().is_some_and(|n| n != 0) && v["msg"].is_string()
                    }))
            {
                let reply: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                let code = reply.get("code").and_then(Value::as_i64).unwrap_or(-1);
                if INVALID_TOKEN_CODES.contains(&code) && attempt == 0 {
                    continue;
                }
                return Err(ApiError::Rejected {
                    what: WHAT,
                    code,
                    msg: reply
                        .get("msg")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                });
            }
            let stream = futures::stream::try_unfold(
                (response, bytes, max_bytes, permit),
                |(mut res, prefix, left, permit)| async move {
                    let chunk = if !prefix.is_empty() {
                        prefix
                    } else if let Some(chunk) = res
                        .chunk()
                        .await
                        .map_err(|_| std::io::Error::other("attachment interrupted"))?
                    {
                        chunk.to_vec()
                    } else {
                        return Ok(None);
                    };
                    let remaining = left
                        .checked_sub(chunk.len())
                        .ok_or_else(|| std::io::Error::other("attachment too large"))?;
                    Ok(Some((chunk, (res, Vec::new(), remaining, permit))))
                },
            );
            return Ok((Box::pin(stream), mime));
        }
        Err(ApiError::Shape { what: WHAT })
    }

    /// A user's display name; the open id itself when the lookup fails.
    pub async fn user_name(&self, open_id: &str) -> String {
        if let Ok(cache) = self.user_names.lock()
            && let Some((name, expires)) = cache.get(open_id)
            && *expires > Instant::now()
        {
            return name.clone();
        }
        let path = format!("/open-apis/contact/v3/users/{open_id}?user_id_type=open_id");
        let found = self
            .call("look up a user", Method::GET, &path, None)
            .await
            .ok()
            .and_then(|data| {
                data.pointer("/data/user/name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
            });
        let ttl = if found.is_some() {
            NAME_TTL
        } else {
            NAME_MISS_TTL
        };
        let name = found.unwrap_or_else(|| open_id.to_owned());
        if let Ok(mut cache) = self.user_names.lock() {
            cache.insert(open_id.to_owned(), (name.clone(), Instant::now() + ttl));
        }
        name
    }

    /// A chat's display name; the chat id itself when the lookup fails.
    pub async fn chat_name(&self, chat_id: &str) -> String {
        if let Ok(cache) = self.chat_names.lock()
            && let Some(name) = cache.get(chat_id)
        {
            return name.clone();
        }
        let path = format!("/open-apis/im/v1/chats/{chat_id}");
        let found = self
            .call("look up a chat", Method::GET, &path, None)
            .await
            .ok()
            .and_then(|data| {
                data.pointer("/data/name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
            });
        match found {
            Some(name) => {
                if let Ok(mut cache) = self.chat_names.lock() {
                    cache.insert(chat_id.to_owned(), name.clone());
                }
                name
            }
            None => chat_id.to_owned(),
        }
    }

    /// One authenticated call; a rejected token is renewed once.
    async fn call(
        &self,
        what: &'static str,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, ApiError> {
        self.authorized(what, method, path, |request| match &body {
            Some(value) => request.json(value),
            None => request,
        })
        .await
    }

    async fn authorized(
        &self,
        what: &'static str,
        method: Method,
        path: &str,
        build: impl Fn(reqwest::RequestBuilder) -> reqwest::RequestBuilder,
    ) -> Result<Value, ApiError> {
        for attempt in 0..2 {
            let token = self.tenant_token(attempt > 0).await?;
            let request = self
                .http
                .request(method.clone(), format!("{}{path}", self.config.base_url))
                .bearer_auth(token);
            let reply = self.read(what, build(request)).await?;
            let code = reply.get("code").and_then(Value::as_i64).unwrap_or(0);
            if INVALID_TOKEN_CODES.contains(&code) && attempt == 0 {
                continue;
            }
            if code != 0 {
                return Err(ApiError::Rejected {
                    what,
                    code,
                    msg: reply
                        .get("msg")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                });
            }
            return Ok(reply);
        }
        Err(ApiError::Shape { what })
    }

    async fn permit(
        &self,
        what: &'static str,
    ) -> Result<tokio::sync::OwnedSemaphorePermit, ApiError> {
        let permit = self
            .requests
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| ApiError::Shape { what })?;
        let mut next = self.next.lock().await;
        if *next > tokio::time::Instant::now() {
            tokio::time::sleep_until(*next).await;
        }
        *next = tokio::time::Instant::now() + Duration::from_millis(25);
        Ok(permit)
    }

    async fn read(
        &self,
        what: &'static str,
        request: reqwest::RequestBuilder,
    ) -> Result<Value, ApiError> {
        let http = |source| ApiError::Http { what, source };
        let _permit = self.permit(what).await?;
        request
            .send()
            .await
            .map_err(http)?
            .json::<Value>()
            .await
            .map_err(http)
    }

    pub(crate) async fn tenant_token(&self, renew: bool) -> Result<String, ApiError> {
        const WHAT: &str = "tenant token";
        let mut cached = self.token.lock().await;
        if !renew
            && let Some((token, expires)) = cached.as_ref()
            && *expires > Instant::now()
        {
            return Ok(token.clone());
        }
        #[derive(Deserialize)]
        struct TokenReply {
            code: i64,
            #[serde(default)]
            msg: String,
            tenant_access_token: Option<String>,
            #[serde(default)]
            expire: u64,
        }
        let request = self
            .http
            .post(format!(
                "{}/open-apis/auth/v3/tenant_access_token/internal",
                self.config.base_url
            ))
            .json(&json!({ "app_id": self.config.app_id, "app_secret": self.config.app_secret }));
        let reply = self.read(WHAT, request).await?;
        let reply: TokenReply =
            serde_json::from_value(reply).map_err(|_| ApiError::Shape { what: WHAT })?;
        let Some(token) = reply.tenant_access_token.filter(|_| reply.code == 0) else {
            return Err(ApiError::Rejected {
                what: WHAT,
                code: reply.code,
                msg: reply.msg,
            });
        };
        let lifetime = Duration::from_secs(reply.expire).saturating_sub(TOKEN_MARGIN);
        *cached = Some((token.clone(), Instant::now() + lifetime));
        Ok(token)
    }
}

fn sent_of(what: &'static str, data: &Value) -> Result<Sent, ApiError> {
    let message_id = data
        .pointer("/data/message_id")
        .and_then(Value::as_str)
        .ok_or(ApiError::Shape { what })?;
    Ok(Sent {
        message_id: message_id.to_owned(),
        thread_id: data
            .pointer("/data/thread_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned),
    })
}
