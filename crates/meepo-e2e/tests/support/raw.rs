//! A hand-written worker: speaks the protocol frame by frame so a test can send exactly the
//! sequences a real worker never would.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{Error, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

pub struct RawWorker {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next_id: i64,
    /// Requests and notifications of the server not yet looked at.
    pub inbox: VecDeque<Value>,
}

/// The error of a response, as the server sent it.
#[derive(Debug)]
pub struct Failure {
    pub reason: String,
    pub message: String,
    pub detail: Value,
}

impl RawWorker {
    /// Opens the socket with `bearer` (or none) without sending anything.
    pub async fn open(addr: SocketAddr, bearer: Option<&str>) -> Result<RawWorker, Error> {
        let mut request = format!("ws://{addr}/ws/worker")
            .into_client_request()
            .unwrap();
        let headers = request.headers_mut();
        if let Some(token) = bearer {
            headers.insert(
                "Authorization",
                HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
            );
        }
        headers.insert(
            "Sec-WebSocket-Protocol",
            HeaderValue::from_static("meepo.worker.v3"),
        );
        let (socket, _) = connect_async(request).await?;
        Ok(RawWorker {
            socket,
            next_id: 1,
            inbox: VecDeque::new(),
        })
    }

    /// Sends a request and waits for its response; other frames are kept in `inbox`.
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value, Failure> {
        let id = self.next_id;
        self.next_id += 1;
        let frame = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.socket
            .send(Message::Text(frame.to_string().into()))
            .await
            .unwrap();
        loop {
            let frame = self
                .read()
                .await
                .expect("the socket closed while waiting for a response");
            if frame.get("method").is_none() && frame["id"] == json!(id) {
                return match frame.get("error") {
                    Some(error) => Err(Failure {
                        message: error["message"].as_str().unwrap_or("").to_owned(),
                        reason: error["data"]["reason"].as_str().unwrap_or("").to_owned(),
                        detail: error["data"]["detail"].clone(),
                    }),
                    None => Ok(frame["result"].clone()),
                };
            }
            self.inbox.push_back(frame);
        }
    }

    /// Answers a server request with `result`.
    pub async fn respond(&mut self, id: &Value, result: Value) {
        let frame = json!({"jsonrpc": "2.0", "id": id, "result": result});
        self.socket
            .send(Message::Text(frame.to_string().into()))
            .await
            .unwrap();
    }

    /// The next frame from the server, or `None` once the socket is closed.
    pub async fn read(&mut self) -> Option<Value> {
        loop {
            match self.socket.next().await? {
                Ok(Message::Text(text)) => {
                    return Some(serde_json::from_str(text.as_str()).unwrap());
                }
                Ok(Message::Close(_)) | Err(_) => return None,
                Ok(_) => {}
            }
        }
    }

    /// The next server request or notification named `method`, waiting up to `wait`.
    pub async fn expect(&mut self, method: &str, wait: Duration) -> Option<Value> {
        if let Some(position) = self.inbox.iter().position(|f| f["method"] == method) {
            return self.inbox.remove(position);
        }
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let frame = tokio::time::timeout_at(deadline, self.read())
                .await
                .ok()??;
            if frame["method"] == method {
                return Some(frame);
            }
            self.inbox.push_back(frame);
        }
    }

    /// Whether the server closes the socket within `wait`.
    pub async fn closed_within(&mut self, wait: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            match tokio::time::timeout_at(deadline, self.read()).await {
                Err(_) => return false,
                Ok(None) => return true,
                Ok(Some(frame)) => self.inbox.push_back(frame),
            }
        }
    }

    /// `worker.hello` for `worker_id`.
    pub async fn hello(&mut self, worker_id: &str, protocol: (u32, u32)) -> Result<Value, Failure> {
        self.call(
            "worker.hello",
            json!({
                "protocol": {"min": protocol.0, "max": protocol.1},
                "workerId": worker_id, "hostname": "raw-host", "os": "linux", "arch": "x86_64",
                "tags": [], "capacity": {"maxSlots": 2}, "version": "0", "features": []
            }),
        )
        .await
    }

    /// The whole handshake with nothing active.
    pub async fn greet(&mut self, worker_id: &str) {
        self.hello(worker_id, (3, 3)).await.unwrap();
        self.call(
            "run.reconcile",
            json!({"active": [], "recentlyFinished": []}),
        )
        .await
        .unwrap();
        self.call("worker.ready", json!({})).await.unwrap();
    }

    /// Waits for the next `run.dispatch`, answers it `accepted` and returns its params.
    pub async fn accept_dispatch(&mut self) -> Value {
        let request = self
            .expect("run.dispatch", Duration::from_secs(10))
            .await
            .expect("no dispatch arrived");
        self.respond(&request["id"], json!({"status": "accepted"}))
            .await;
        request["params"].clone()
    }

    pub async fn append(
        &mut self,
        run_id: &str,
        epoch: u64,
        events: Vec<(u64, Value)>,
    ) -> Result<Value, Failure> {
        let events: Vec<Value> = events
            .into_iter()
            .map(|(seq, event)| json!({"seq": seq, "event": event}))
            .collect();
        self.call(
            "events.append",
            json!({"runId": run_id, "dispatchEpoch": epoch, "events": events}),
        )
        .await
    }
}

pub fn started(worker_id: &str) -> Value {
    json!({"type": "run_started", "workerId": worker_id})
}

pub fn assistant_text(content: &str) -> Value {
    json!({"type": "assistant_text", "content": content})
}

pub fn completed() -> Value {
    json!({"type": "run_completed"})
}
