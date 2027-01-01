//! A fake Feishu platform: the OpenAPI calls the channel makes and the long connection it
//! listens on, with everything it was asked to do recorded for the test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{Method, Uri};
use axum::response::{IntoResponse, Json, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures::{SinkExt, StreamExt};
use meepo_feishu::proto::{Frame, Header, METHOD_CONTROL, METHOD_DATA};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};

use super::eventually;

pub const BOT_OPEN_ID: &str = "ou_bot";
pub const APP_ID: &str = "cli_test";
/// When a message says it was sent, unless the test says otherwise.
pub const DEFAULT_SENT_AT_MS: i64 = 1_700_000_000_000;

/// One OpenAPI call the channel made.
#[derive(Debug, Clone)]
pub struct Call {
    pub method: String,
    pub path: String,
    pub body: Value,
}

/// A card as the channel built and updated it.
#[derive(Debug, Clone, Default)]
pub struct CardLog {
    pub created: Value,
    /// Every `card.update` body, in arrival order.
    pub updates: Vec<Value>,
    pub streaming_off: bool,
    pub sequences: Vec<u64>,
}

impl CardLog {
    fn latest(&self) -> Value {
        let data = self
            .updates
            .last()
            .map(|update| &update["card"]["data"])
            .unwrap_or(&self.created["data"]);
        serde_json::from_str(data.as_str().expect("card data")).expect("card JSON")
    }

    /// Visible answer and status text, excluding actions and collapsed details.
    pub fn text(&self) -> String {
        let card = self.latest();
        fn collect<'a>(items: &'a Value, text: &mut Vec<&'a str>) {
            for item in items.as_array().into_iter().flatten() {
                match item["tag"].as_str() {
                    Some("column_set") => collect(&item["columns"], text),
                    Some("column") => collect(&item["elements"], text),
                    Some("div") => text.extend(item["text"]["content"].as_str()),
                    Some("markdown") => text.extend(item["content"].as_str()),
                    _ => {}
                }
            }
        }
        let mut text = Vec::new();
        collect(&card["body"]["elements"], &mut text);
        text.join("\n")
    }

    /// Callbacks of the requested kind in the current layout, including nested controls.
    pub fn callbacks(&self, action: &str) -> Vec<Value> {
        fn walk(node: &Value, out: &mut Vec<Value>) {
            match node {
                Value::Object(map) => {
                    if let Some(behaviors) = map.get("behaviors").and_then(Value::as_array) {
                        out.extend(behaviors.iter().filter_map(|b| b.get("value").cloned()));
                    }
                    map.values().for_each(|child| walk(child, out));
                }
                Value::Array(items) => items.iter().for_each(|child| walk(child, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        walk(&self.latest(), &mut out);
        out.retain(|v| v["action"] == action);
        out
    }

    pub fn has_stop_button(&self) -> bool {
        !self.callbacks("abort_run").is_empty()
    }
}

struct Inner {
    calls: Mutex<Vec<Call>>,
    cards: Mutex<HashMap<String, CardLog>>,
    reject_update: Mutex<Option<(String, Arc<tokio::sync::Notify>)>>,
    counter: AtomicU64,
    socket: Mutex<Option<mpsc::UnboundedSender<Vec<u8>>>>,
    acks: Mutex<HashMap<String, oneshot::Sender<Option<Value>>>>,
    addr: Mutex<Option<SocketAddr>>,
    /// Messages the platform lists and returns by id, as the OpenAPI items.
    messages: Mutex<Vec<Value>>,
    raw_details: Mutex<HashMap<String, Vec<Value>>>,
    /// The reply a `uuid` produced, so a repeated send returns the first message.
    uuids: Mutex<HashMap<String, Value>>,
    /// Image resources by file key: bytes and mime type.
    resources: Mutex<HashMap<String, (Vec<u8>, String)>>,
    /// The card entity each card message shows.
    message_cards: Mutex<HashMap<String, String>>,
    /// How long the lookup of a message's card takes to answer.
    lookup_delay: Mutex<std::time::Duration>,
}

#[derive(Clone)]
pub struct FakeFeishu(Arc<Inner>);

impl FakeFeishu {
    pub async fn start() -> FakeFeishu {
        let inner = Arc::new(Inner {
            calls: Mutex::new(vec![]),
            cards: Mutex::new(HashMap::new()),
            reject_update: Mutex::new(None),
            counter: AtomicU64::new(0),
            socket: Mutex::new(None),
            acks: Mutex::new(HashMap::new()),
            addr: Mutex::new(None),
            messages: Mutex::new(vec![]),
            raw_details: Mutex::new(HashMap::new()),
            uuids: Mutex::new(HashMap::new()),
            resources: Mutex::new(HashMap::new()),
            message_cards: Mutex::new(HashMap::new()),
            lookup_delay: Mutex::new(std::time::Duration::ZERO),
        });
        let app = Router::new()
            .route("/ws", axum::routing::get(upgrade))
            .fallback(api)
            .with_state(inner.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        *inner.addr.lock().unwrap() = Some(listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        FakeFeishu(inner)
    }

    /// Makes the platform slow to say which card a message shows, the last thing the server asks
    /// before it records a question: the card is on screen and can be pressed meanwhile.
    pub fn slow_card_lookup(&self, delay: std::time::Duration) {
        *self.0.lookup_delay.lock().unwrap() = delay;
    }

    /// Hold one edit until the test releases it, then simulate a platform rejection.
    pub fn reject_next_update(&self, card_id: &str) -> Arc<tokio::sync::Notify> {
        let release = Arc::new(tokio::sync::Notify::new());
        *self.0.reject_update.lock().unwrap() = Some((card_id.to_owned(), release.clone()));
        release
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.0.addr.lock().unwrap().unwrap())
    }

    /// Waits until the channel's long connection is up.
    pub async fn connected(&self) {
        eventually("the channel to open its long connection", || async {
            self.0.socket.lock().unwrap().is_some()
        })
        .await;
    }

    /// Pushes an event and returns what the channel answered in its acknowledgement.
    pub async fn push(&self, event_type: &str, event: Value) -> Option<Value> {
        self.connected().await;
        let id = format!("push-{}", self.0.counter.fetch_add(1, Ordering::SeqCst));
        let envelope = json!({
            "schema": "2.0",
            "header": { "event_type": event_type, "event_id": id },
            "event": event,
        });
        let frame = Frame {
            method: METHOD_DATA,
            headers: vec![
                header("type", "event"),
                header("message_id", &id),
                header("sum", "1"),
                header("seq", "0"),
                header("trace_id", &id),
            ],
            payload: envelope.to_string().into_bytes(),
            ..Frame::default()
        };
        let (ack_tx, ack_rx) = oneshot::channel();
        self.0.acks.lock().unwrap().insert(id, ack_tx);
        let sender = self.0.socket.lock().unwrap().clone().unwrap();
        sender.send(frame.encode()).unwrap();
        tokio::time::timeout(Duration::from_secs(10), ack_rx)
            .await
            .expect("the channel acknowledges the event")
            .unwrap()
    }

    /// A text message from a person.
    pub async fn say(&self, spec: &Say<'_>) {
        self.push("im.message.receive_v1", message_event(spec))
            .await;
    }

    /// Forgets the long connection, so [`FakeFeishu::connected`] waits for a new one.
    pub fn forget_connection(&self) {
        *self.0.socket.lock().unwrap() = None;
    }

    pub fn stop_button(&self, run_id: &str) -> Value {
        self.cards()
            .values()
            .flat_map(|c| c.callbacks("abort_run"))
            .find(|value| value["runId"] == run_id)
            .expect("Stop for the active run")
    }

    pub async fn press_stop_in(&self, value: &Value, operator: &str, chat: &str) {
        self.push(
            "card.action.trigger",
            json!({
                "operator": { "open_id": operator },
                "context": {"open_chat_id": chat},
                "action": { "value": value },
            }),
        )
        .await;
    }

    /// Extra detail visible only on a single-message lookup with raw cards.
    pub fn seed_detail(&self, id: &str, items: Vec<Value>) {
        self.0
            .raw_details
            .lock()
            .unwrap()
            .insert(id.to_owned(), items);
    }

    /// Puts a message into the chat's history, as the list and get calls will show it.
    pub fn seed(&self, message: &Seed<'_>) {
        let mut item = json!({
            "message_id": message.message_id,
            "chat_id": message.chat_id,
            "msg_type": message.message_type,
            "create_time": message.at_ms.to_string(),
            "deleted": false,
            "sender": match message.sender {
                Sender::User(id) => json!({"id": id, "id_type": "open_id", "sender_type": "user"}),
                Sender::App(id) => json!({"id": id, "id_type": "app_id", "sender_type": "app"}),
            },
            "body": { "content": message.content.clone().unwrap_or_else(|| {
                json!({ "text": message.text }).to_string()
            }) },
        });
        for (key, value) in [
            ("thread_id", message.thread_id),
            ("root_id", message.root_id),
            ("parent_id", message.parent_id),
        ] {
            if let Some(value) = value {
                item[key] = json!(value);
            }
        }
        if !message.mentions.is_empty() {
            item["mentions"] = json!(
                message
                    .mentions
                    .iter()
                    .map(|(key, name, open_id)| json!({"key": key, "name": name, "id": open_id}))
                    .collect::<Vec<_>>()
            );
        }
        self.0.messages.lock().unwrap().push(item);
    }

    /// Makes an attachment downloadable as a message resource.
    pub fn add_resource(&self, file_key: &str, bytes: Vec<u8>, mime_type: &str) {
        self.0
            .resources
            .lock()
            .unwrap()
            .insert(file_key.to_owned(), (bytes, mime_type.to_owned()));
    }

    /// The press of a button or a form submission on a card; returns the callback's answer.
    pub async fn press(
        &self,
        operator: &str,
        value: Value,
        form_value: Option<Value>,
    ) -> Option<Value> {
        let mut action = json!({ "value": value });
        if let Some(form) = form_value {
            action["form_value"] = form;
        }
        self.push(
            "card.action.trigger",
            json!({ "operator": { "open_id": operator }, "action": action }),
        )
        .await
    }

    /// The text messages the app sent into chats (not replies), as `(chat id, text)`.
    pub fn sent_texts(&self) -> Vec<(String, String)> {
        self.calls("POST", "/open-apis/im/v1/messages")
            .into_iter()
            .filter(|call| !call.path.contains("/reply") && call.body["msg_type"] == "text")
            .map(|call| {
                let content: Value =
                    serde_json::from_str(call.body["content"].as_str().unwrap()).unwrap();
                (
                    call.body["receive_id"].as_str().unwrap().to_owned(),
                    content["text"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    pub fn calls(&self, method: &str, path_contains: &str) -> Vec<Call> {
        self.0
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| call.method == method && call.path.contains(path_contains))
            .cloned()
            .collect()
    }

    /// Reply calls, as `(parent message, body)`.
    pub fn replies(&self) -> Vec<(String, Value)> {
        self.calls("POST", "/reply")
            .into_iter()
            .map(|call| {
                let parent = call.path.split('/').rev().nth(1).unwrap().to_owned();
                (parent, call.body)
            })
            .collect()
    }

    /// The text of the plain replies sent.
    pub fn reply_texts(&self) -> Vec<String> {
        self.replies()
            .into_iter()
            .filter(|(_, body)| body["msg_type"] == "text")
            .map(|(_, body)| {
                let content: Value =
                    serde_json::from_str(body["content"].as_str().unwrap()).unwrap();
                content["text"].as_str().unwrap().to_owned()
            })
            .collect()
    }

    pub fn cards(&self) -> HashMap<String, CardLog> {
        self.0.cards.lock().unwrap().clone()
    }

    /// The card a reply put into the chat: `(card id, parent message, reply body)`.
    pub fn card_replies(&self) -> Vec<(String, String, Value)> {
        self.replies()
            .into_iter()
            .filter(|(_, body)| body["msg_type"] == "interactive")
            .map(|(parent, body)| {
                let content: Value =
                    serde_json::from_str(body["content"].as_str().unwrap()).unwrap();
                (
                    content["data"]["card_id"].as_str().unwrap().to_owned(),
                    parent,
                    body,
                )
            })
            .collect()
    }
}

/// A message to put into the chat.
pub struct Say<'a> {
    pub message_id: &'a str,
    pub chat_id: &'a str,
    pub sender: &'a str,
    pub text: &'a str,
    pub group: bool,
    pub mention_bot: bool,
    pub thread_id: Option<&'a str>,
    pub message_type: &'a str,
    pub content: Option<String>,
    /// The quoted message.
    pub parent_id: Option<&'a str>,
    /// Another bot speaking.
    pub from_bot: bool,
    /// When it was sent, epoch ms.
    pub at_ms: i64,
}

impl<'a> Say<'a> {
    /// A private message.
    pub fn dm(message_id: &'a str, text: &'a str) -> Say<'a> {
        Say {
            message_id,
            chat_id: "oc_dm",
            sender: "ou_user",
            text,
            group: false,
            mention_bot: false,
            thread_id: None,
            message_type: "text",
            content: None,
            parent_id: None,
            from_bot: false,
            at_ms: DEFAULT_SENT_AT_MS,
        }
    }

    /// A group message that mentions the bot.
    pub fn mention(message_id: &'a str, chat_id: &'a str, text: &'a str) -> Say<'a> {
        Say {
            chat_id,
            group: true,
            mention_bot: true,
            ..Say::dm(message_id, text)
        }
    }
}

/// Who sent a seeded message.
pub enum Sender<'a> {
    User(&'a str),
    App(&'a str),
}

/// A message already in the chat's history.
pub struct Seed<'a> {
    pub message_id: &'a str,
    pub chat_id: &'a str,
    pub sender: Sender<'a>,
    pub text: &'a str,
    pub at_ms: i64,
    pub message_type: &'a str,
    pub content: Option<String>,
    pub thread_id: Option<&'a str>,
    pub root_id: Option<&'a str>,
    pub parent_id: Option<&'a str>,
    /// `(key, name, open id)`.
    pub mentions: Vec<(&'a str, &'a str, &'a str)>,
}

impl<'a> Seed<'a> {
    /// A text message from a person in the main stream.
    pub fn user(message_id: &'a str, chat_id: &'a str, open_id: &'a str, text: &'a str) -> Self {
        Seed {
            message_id,
            chat_id,
            sender: Sender::User(open_id),
            text,
            at_ms: DEFAULT_SENT_AT_MS,
            message_type: "text",
            content: None,
            thread_id: None,
            root_id: None,
            parent_id: None,
            mentions: vec![],
        }
    }
}

fn header(key: &str, value: &str) -> Header {
    Header {
        key: key.to_owned(),
        value: value.to_owned(),
    }
}

async fn upgrade(State(inner): State<Arc<Inner>>, upgrade: WebSocketUpgrade) -> impl IntoResponse {
    upgrade.on_upgrade(move |socket| connection(inner, socket))
}

async fn connection(inner: Arc<Inner>, socket: WebSocket) {
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
    *inner.socket.lock().unwrap() = Some(tx.clone());
    tokio::spawn(async move {
        while let Some(bytes) = rx.recv().await {
            if sink.send(Message::Binary(bytes.into())).await.is_err() {
                break;
            }
        }
    });
    while let Some(Ok(message)) = stream.next().await {
        let Message::Binary(bytes) = message else {
            continue;
        };
        let Ok(frame) = Frame::decode(&bytes) else {
            continue;
        };
        if frame.method == METHOD_CONTROL {
            let pong = Frame {
                method: METHOD_CONTROL,
                headers: vec![header("type", "pong")],
                payload: json!({ "PingInterval": 120 }).to_string().into_bytes(),
                ..Frame::default()
            };
            let _ = tx.send(pong.encode());
            continue;
        }
        let id = frame.header("message_id").unwrap_or_default().to_owned();
        let answer: Value = serde_json::from_slice(&frame.payload).unwrap_or_default();
        let data = answer["data"]
            .as_str()
            .and_then(|encoded| STANDARD.decode(encoded).ok())
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        if let Some(waiting) = inner.acks.lock().unwrap().remove(&id) {
            let _ = waiting.send(data);
        }
    }
    *inner.socket.lock().unwrap() = None;
}

async fn api(State(inner): State<Arc<Inner>>, method: Method, uri: Uri, body: Bytes) -> Response {
    let path = uri.path().to_owned();
    let query = uri.query().unwrap_or_default().to_owned();
    let body: Value = serde_json::from_slice(&body)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&body).into_owned()));
    inner.calls.lock().unwrap().push(Call {
        method: method.to_string(),
        path: path.clone(),
        body: body.clone(),
    });
    let next = |prefix: &str| format!("{prefix}_{}", inner.counter.fetch_add(1, Ordering::SeqCst));
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let reply = match (method.as_str(), segments.as_slice()) {
        ("POST", ["open-apis", "im", "v1", "files"]) => {
            json!({"code":0,"data":{"file_key":"file_uploaded"}})
        }
        ("POST", ["open-apis", "im", "v1", "images"]) => {
            json!({"code":0,"data":{"image_key":"img_uploaded"}})
        }
        ("POST", ["callback", "ws", "endpoint"]) => {
            let addr = inner.addr.lock().unwrap().unwrap();
            json!({ "code": 0, "msg": "ok", "data": {
                "URL": format!("ws://{addr}/ws?device_id=d1&service_id=7"),
                "ClientConfig": { "PingInterval": 120, "ReconnectInterval": 1 },
            }})
        }
        ("POST", ["open-apis", "auth", "v3", "tenant_access_token", "internal"]) => {
            json!({ "code": 0, "tenant_access_token": "t-fake", "expire": 7200 })
        }
        ("GET", ["open-apis", "bot", "v3", "info"]) => {
            json!({ "code": 0, "bot": { "open_id": BOT_OPEN_ID, "app_name": "Meepo" } })
        }
        ("POST", ["open-apis", "im", "v1", "messages", root, "reply"]) => {
            let once = body["uuid"].as_str().map(str::to_owned);
            let first = once
                .as_ref()
                .and_then(|uuid| inner.uuids.lock().unwrap().get(uuid).cloned());
            match first {
                Some(data) => json!({ "code": 0, "data": data }),
                None => {
                    let in_thread = body["reply_in_thread"] == true;
                    let message_id = next("om_reply");
                    let mut data = json!({ "message_id": message_id });
                    if in_thread {
                        data["thread_id"] = json!(format!("omt_{root}"));
                    }
                    if body["msg_type"] == "interactive" {
                        let content: Value =
                            serde_json::from_str(body["content"].as_str().unwrap_or("{}"))
                                .unwrap_or_default();
                        if let Some(card) = content["data"]["card_id"].as_str() {
                            inner
                                .message_cards
                                .lock()
                                .unwrap()
                                .insert(message_id, card.to_owned());
                        }
                    }
                    if let Some(uuid) = once {
                        inner.uuids.lock().unwrap().insert(uuid, data.clone());
                    }
                    json!({ "code": 0, "data": data })
                }
            }
        }
        ("POST", ["open-apis", "im", "v1", "messages"]) => {
            let once = body["uuid"].as_str().map(str::to_owned);
            let first = once
                .as_ref()
                .and_then(|uuid| inner.uuids.lock().unwrap().get(uuid).cloned());
            let data = first.unwrap_or_else(|| {
                let data = json!({ "message_id": next("om_sent") });
                if let Some(uuid) = once {
                    inner.uuids.lock().unwrap().insert(uuid, data.clone());
                }
                data
            });
            json!({ "code": 0, "data": data })
        }
        ("POST", ["open-apis", "cardkit", "v1", "cards"]) => {
            let id = next("card");
            inner.cards.lock().unwrap().insert(
                id.clone(),
                CardLog {
                    created: body.clone(),
                    ..CardLog::default()
                },
            );
            json!({ "code": 0, "data": { "card_id": id } })
        }
        ("POST", ["open-apis", "cardkit", "v1", "cards", "id_convert"]) => {
            let delay = *inner.lookup_delay.lock().unwrap();
            tokio::time::sleep(delay).await;
            let card = body["message_id"]
                .as_str()
                .and_then(|id| inner.message_cards.lock().unwrap().get(id).cloned());
            match card {
                Some(card_id) => json!({ "code": 0, "data": { "card_id": card_id } }),
                None => json!({ "code": 0, "data": {} }),
            }
        }
        ("PUT", ["open-apis", "cardkit", "v1", "cards", id]) => {
            let reject = inner
                .reject_update
                .lock()
                .unwrap()
                .take_if(|(target, _)| target == *id || target == "*");
            if let Some((_, release)) = reject {
                release.notified().await;
                return Json(json!({"code": 500, "msg": "temporarily unavailable"}))
                    .into_response();
            }
            let mut cards = inner.cards.lock().unwrap();
            match cards.get_mut(*id) {
                Some(card) => {
                    card.sequences.push(body["sequence"].as_u64().unwrap_or(0));
                    card.updates.push(body.clone());
                    json!({ "code": 0 })
                }
                None => json!({ "code": 300_313, "msg": "no such card" }),
            }
        }
        ("PATCH", ["open-apis", "cardkit", "v1", "cards", id, "settings"]) => {
            if let Some(card) = inner.cards.lock().unwrap().get_mut(*id) {
                card.streaming_off = true;
                card.sequences.push(body["sequence"].as_u64().unwrap_or(0));
            }
            json!({ "code": 0 })
        }
        ("GET", ["open-apis", "contact", "v3", "users", id]) => {
            json!({ "code": 0, "data": { "user": { "name": format!("User {id}") } } })
        }
        ("GET", ["open-apis", "im", "v1", "chats", _]) => {
            json!({ "code": 0, "data": { "name": "test-group" } })
        }
        ("GET", ["open-apis", "im", "v1", "messages"]) => list(&inner, &query),
        ("GET", ["open-apis", "im", "v1", "messages", id]) => {
            if query.contains("card_msg_content_type=raw_card_content")
                && let Some(items) = inner.raw_details.lock().unwrap().get(*id)
            {
                return Json(json!({ "code": 0, "data": { "items": items } })).into_response();
            }
            let found = inner
                .messages
                .lock()
                .unwrap()
                .iter()
                .find(|item| item["message_id"] == *id)
                .cloned();
            match found {
                Some(item) => json!({ "code": 0, "data": { "items": [item] } }),
                None => json!({ "code": 230_002, "msg": "no such message" }),
            }
        }
        ("GET", ["open-apis", "im", "v1", "messages", _, "resources", key]) => {
            let resource = inner.resources.lock().unwrap().get(*key).cloned();
            return match resource {
                Some((bytes, mime)) => ([("content-type", mime)], bytes).into_response(),
                None => Json(json!({ "code": 234_001, "msg": "no such resource" })).into_response(),
            };
        }
        _ => json!({ "code": 404, "msg": format!("fake feishu has no {method} {path}") }),
    };
    Json(reply).into_response()
}

/// A page of the seeded messages that match a list call's container, time range and order.
fn list(inner: &Inner, query: &str) -> Value {
    let params: HashMap<&str, &str> = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .collect();
    let container = params.get("container_id").copied().unwrap_or_default();
    let by_thread = params.get("container_id_type") == Some(&"thread");
    let seconds = |key: &str| params.get(key).and_then(|value| value.parse::<i64>().ok());
    let (start, end) = (seconds("start_time"), seconds("end_time"));
    let mut items: Vec<Value> = inner
        .messages
        .lock()
        .unwrap()
        .iter()
        .filter(|item| {
            let key = if by_thread { "thread_id" } else { "chat_id" };
            let at = item["create_time"]
                .as_str()
                .and_then(|time| time.parse::<i64>().ok())
                .unwrap_or_default()
                / 1000;
            item[key] == container
                // The platform ignores time bounds inside a thread.
                && (by_thread || (start.is_none_or(|start| at >= start) && end.is_none_or(|end| at <= end)))
        })
        .cloned()
        .collect();
    items.sort_by_key(|item| {
        item["create_time"]
            .as_str()
            .and_then(|time| time.parse::<i64>().ok())
            .unwrap_or_default()
    });
    if params.get("sort_type") == Some(&"ByCreateTimeDesc") {
        items.reverse();
    }
    let size = seconds("page_size").unwrap_or(50) as usize;
    let offset = seconds("page_token").unwrap_or(0) as usize;
    let page: Vec<Value> = items.iter().skip(offset).take(size).cloned().collect();
    let more = offset + page.len() < items.len();
    let mut data = json!({ "items": page, "has_more": more });
    if more {
        data["page_token"] = json!((offset + size).to_string());
    }
    json!({ "code": 0, "data": data })
}

/// The `im.message.receive_v1` event of a message from `spec`.
pub fn message_event(spec: &Say<'_>) -> Value {
    let mut message = json!({
        "message_id": spec.message_id,
        "chat_id": spec.chat_id,
        "chat_type": if spec.group { "group" } else { "p2p" },
        "message_type": spec.message_type,
        "content": spec.content.clone().unwrap_or_else(|| {
            let text = if spec.mention_bot {
                format!("@_user_1 {}", spec.text)
            } else {
                spec.text.to_owned()
            };
            json!({ "text": text }).to_string()
        }),
        "create_time": spec.at_ms.to_string(),
    });
    if spec.mention_bot {
        message["mentions"] = json!([{
            "key": "@_user_1", "name": "Meepo", "id": { "open_id": BOT_OPEN_ID },
        }]);
    }
    if let Some(thread) = spec.thread_id {
        message["thread_id"] = json!(thread);
        message["root_id"] = json!("om_root");
    }
    if let Some(parent) = spec.parent_id {
        message["parent_id"] = json!(parent);
    }
    json!({
        "sender": {
            "sender_id": { "open_id": spec.sender },
            "sender_type": if spec.from_bot { "app" } else { "user" },
        },
        "message": message,
    })
}
