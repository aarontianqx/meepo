//! The Feishu long connection: the app dials out, the platform pushes events over a WebSocket
//! and expects each one to be acknowledged.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::{MissedTickBehavior, interval, sleep};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

use crate::api::FeishuConfig;
use crate::proto::{Frame, Header, METHOD_CONTROL, METHOD_DATA};

const DEFAULT_PING: Duration = Duration::from_secs(120);
const DEFAULT_RETRY: Duration = Duration::from_secs(5);
const MAX_RETRY: Duration = Duration::from_secs(60);
const FRAGMENT_TTL: Duration = Duration::from_secs(10);

/// Receives the events the platform pushes.
#[async_trait]
pub trait EventHandler: Send + Sync {
    async fn connected(&self, online: bool);
    /// Handles one event envelope (`{schema, header, event}`). The result is sent back as the
    /// callback response, which only card actions use.
    async fn handle(&self, envelope: Value) -> Result<Option<Value>, ()>;
}

/// Keeps a long connection up until `shutdown` fires, reconnecting as needed.
pub async fn run(
    config: FeishuConfig,
    handler: Arc<dyn EventHandler>,
    shutdown: CancellationToken,
) {
    let http = reqwest::Client::new();
    let mut retry = DEFAULT_RETRY;
    let mut disconnected = Some(Instant::now());
    while !shutdown.is_cancelled() {
        match connect(&http, &config).await {
            Ok((url, client)) => {
                retry = client
                    .reconnect_interval
                    .unwrap_or(DEFAULT_RETRY)
                    .min(MAX_RETRY);
                match serve(&url, client, &handler, &shutdown, &mut disconnected).await {
                    Ok(()) => {
                        tracing::warn!(app_id = %config.app_id, "feishu long connection closed")
                    }
                    Err(error) => {
                        tracing::warn!(app_id = %config.app_id, %error, "feishu long connection lost");
                    }
                }
                handler.connected(false).await;
                disconnected.get_or_insert_with(Instant::now);
            }
            Err(error) => {
                tracing::warn!(app_id = %config.app_id, %error, "feishu long connection refused");
                retry = (retry * 2).min(MAX_RETRY);
            }
        }
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = sleep(retry) => {}
        }
    }
}

struct ClientConfig {
    ping_interval: Duration,
    reconnect_interval: Option<Duration>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawClientConfig {
    ping_interval: Option<u64>,
    reconnect_interval: Option<u64>,
}

impl From<RawClientConfig> for ClientConfig {
    fn from(raw: RawClientConfig) -> ClientConfig {
        ClientConfig {
            ping_interval: raw
                .ping_interval
                .filter(|seconds| *seconds > 0)
                .map_or(DEFAULT_PING, Duration::from_secs),
            reconnect_interval: raw.reconnect_interval.map(Duration::from_secs),
        }
    }
}

/// Asks the platform where to connect.
async fn connect(
    http: &reqwest::Client,
    config: &FeishuConfig,
) -> Result<(String, ClientConfig), String> {
    let reply: Value = http
        .post(format!("{}/callback/ws/endpoint", config.base_url))
        .header("locale", "zh")
        .json(&json!({ "AppID": config.app_id, "AppSecret": config.app_secret }))
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|error| error.to_string())?
        .json()
        .await
        .map_err(|error| error.to_string())?;
    let code = reply.get("code").and_then(Value::as_i64).unwrap_or(-1);
    if code != 0 {
        let msg = reply.get("msg").and_then(Value::as_str).unwrap_or_default();
        return Err(format!("endpoint request rejected: {code} {msg}"));
    }
    let data = reply.get("data").ok_or("endpoint reply has no data")?;
    let url = data
        .get("URL")
        .and_then(Value::as_str)
        .ok_or("endpoint reply has no URL")?
        .to_owned();
    let client = data
        .get("ClientConfig")
        .cloned()
        .and_then(|raw| serde_json::from_value::<RawClientConfig>(raw).ok())
        .map_or_else(
            || ClientConfig {
                ping_interval: DEFAULT_PING,
                reconnect_interval: None,
            },
            ClientConfig::from,
        );
    Ok((url, client))
}

/// Serves one connection until it closes or `shutdown` fires.
async fn serve(
    url: &str,
    client: ClientConfig,
    handler: &Arc<dyn EventHandler>,
    shutdown: &CancellationToken,
    disconnected: &mut Option<Instant>,
) -> Result<(), String> {
    let service_id = service_id_of(url);
    let (socket, _) = connect_async(url)
        .await
        .map_err(|error| error.to_string())?;
    if let Some(since) = disconnected.take() {
        tracing::info!(
            gap_ms = since.elapsed().as_millis(),
            "feishu long connection up"
        );
    }
    handler.connected(true).await;
    let (mut sink, mut stream) = socket.split();
    let (out, mut outgoing) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let mut ping_every = client.ping_interval;
    let mut pings = interval(ping_every);
    pings.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut fragments: HashMap<String, Fragments> = HashMap::new();
    loop {
        tokio::select! {
            () = shutdown.cancelled() => {
                let _ = sink.close().await;
                return Ok(());
            }
            _ = pings.tick() => {
                let ping = Frame {
                    service: service_id,
                    method: METHOD_CONTROL,
                    headers: vec![header("type", "ping")],
                    ..Frame::default()
                };
                sink.send(Message::Binary(ping.encode().into()))
                    .await
                    .map_err(|error| error.to_string())?;
            }
            Some(bytes) = outgoing.recv() => {
                sink.send(Message::Binary(bytes.into()))
                    .await
                    .map_err(|error| error.to_string())?;
            }
            next = stream.next() => {
                let Some(message) = next else { return Ok(()) };
                let message = message.map_err(|error| error.to_string())?;
                let Message::Binary(bytes) = message else {
                    if matches!(message, Message::Close(_)) {
                        return Ok(());
                    }
                    continue;
                };
                let Ok(frame) = Frame::decode(&bytes) else { continue };
                if frame.method == METHOD_CONTROL {
                    if frame.header("type") == Some("pong")
                        && let Some(new) = pong_interval(&frame)
                        && new != ping_every
                    {
                        ping_every = new;
                        pings = interval(new);
                        pings.set_missed_tick_behavior(MissedTickBehavior::Delay);
                        pings.reset();
                    }
                    continue;
                }
                if frame.method == METHOD_DATA {
                    fragments.retain(|_, held| held.since.elapsed() < FRAGMENT_TTL);
                    if let Some(payload) = merge_fragments(&frame, &mut fragments) {
                        // Serialize durable inserts in socket order. Card callbacks have their
                        // own deadline and never hold up a message acknowledgement.
                        let callback = serde_json::from_slice::<Value>(&payload).ok()
                            .is_some_and(|v| v["header"]["event_type"] == "card.action.trigger");
                        let task = dispatch(frame, payload, handler.clone(), out.clone());
                        if callback {
                            tokio::spawn(task);
                        } else {
                            task.await;
                        }
                    }
                }
            }
        }
    }
}

/// Handles one data frame and sends the acknowledgement frame.
async fn dispatch(
    frame: Frame,
    payload: Vec<u8>,
    handler: Arc<dyn EventHandler>,
    out: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
) {
    let started = Instant::now();
    let result = match serde_json::from_slice::<Value>(&payload) {
        Ok(envelope) => handler.handle(envelope).await,
        Err(error) => {
            tracing::warn!(%error, "feishu event is not JSON");
            Err(())
        }
    };
    let mut ack = frame;
    ack.headers
        .push(header("biz_rt", &started.elapsed().as_millis().to_string()));
    let mut body = json!({ "code": if result.is_ok(){200}else{500}, "headers": {} });
    if let Ok(Some(result)) = result {
        body["data"] = Value::String(STANDARD.encode(result.to_string()));
    }
    ack.payload = body.to_string().into_bytes();
    let _ = out.send(ack.encode());
}

fn header(key: &str, value: &str) -> Header {
    Header {
        key: key.to_owned(),
        value: value.to_owned(),
    }
}

fn service_id_of(url: &str) -> i32 {
    url.split_once('?')
        .map(|(_, query)| query)
        .and_then(|query| {
            query
                .split('&')
                .find_map(|pair| pair.strip_prefix("service_id="))
        })
        .and_then(|value| value.parse().ok())
        .unwrap_or(0)
}

fn pong_interval(frame: &Frame) -> Option<Duration> {
    let config: RawClientConfig = serde_json::from_slice(&frame.payload).ok()?;
    config
        .ping_interval
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
}

struct Fragments {
    parts: Vec<Option<Vec<u8>>>,
    since: Instant,
}

/// The whole payload once all its fragments have arrived.
fn merge_fragments(frame: &Frame, held: &mut HashMap<String, Fragments>) -> Option<Vec<u8>> {
    let count: usize = frame
        .header("sum")
        .and_then(|sum| sum.parse().ok())
        .unwrap_or(1);
    if count <= 1 {
        return Some(frame.payload.clone());
    }
    let index: usize = frame
        .header("seq")
        .and_then(|seq| seq.parse().ok())
        .unwrap_or(0);
    let id = frame.header("message_id").unwrap_or_default().to_owned();
    let entry = held.entry(id.clone()).or_insert_with(|| Fragments {
        parts: vec![None; count],
        since: Instant::now(),
    });
    *entry.parts.get_mut(index)? = Some(frame.payload.clone());
    if entry.parts.iter().any(Option::is_none) {
        return None;
    }
    let done = held.remove(&id)?;
    Some(done.parts.into_iter().flatten().flatten().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fragment(id: &str, sum: usize, seq: usize, payload: &[u8]) -> Frame {
        Frame {
            method: METHOD_DATA,
            headers: vec![
                header("message_id", id),
                header("sum", &sum.to_string()),
                header("seq", &seq.to_string()),
            ],
            payload: payload.to_vec(),
            ..Frame::default()
        }
    }

    #[test]
    fn fragments_merge_in_order_whatever_the_arrival_order() {
        let mut held = HashMap::new();
        assert_eq!(merge_fragments(&fragment("m", 3, 2, b"c"), &mut held), None);
        assert_eq!(merge_fragments(&fragment("m", 3, 0, b"a"), &mut held), None);
        assert_eq!(
            merge_fragments(&fragment("m", 3, 1, b"b"), &mut held),
            Some(b"abc".to_vec())
        );
        assert!(held.is_empty());
    }

    #[test]
    fn a_single_frame_passes_through() {
        let frame = Frame {
            payload: b"x".to_vec(),
            ..Frame::default()
        };
        assert_eq!(
            merge_fragments(&frame, &mut HashMap::new()),
            Some(b"x".to_vec())
        );
    }

    #[test]
    fn the_service_id_comes_from_the_connect_url() {
        assert_eq!(
            service_id_of("wss://h/ws?device_id=1&service_id=33554678"),
            33_554_678
        );
        assert_eq!(service_id_of("wss://h/ws"), 0);
    }
}
