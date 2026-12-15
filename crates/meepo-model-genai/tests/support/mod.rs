//! A canned HTTP server that records what the client sent, and helpers to drive one request.
#![allow(dead_code)] // each test file uses a different subset
#![allow(clippy::unwrap_used, clippy::expect_used)] // test support, not a #[test] item

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderName, HeaderValue, StatusCode, Uri};
use axum::response::Response;
use meepo_agent::{Message, ModelClient, ModelEvent, ModelRequest, Part, ToolSpec};
use meepo_model_genai::{Endpoint, GenaiClient, Protocol};
use serde_json::{Value, json};
use tokio::net::TcpListener;

/// One canned answer.
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: String,
}

impl Reply {
    /// A successful event stream.
    pub fn sse(body: String) -> Reply {
        Reply {
            status: 200,
            headers: vec![("content-type", "text/event-stream".to_owned())],
            body,
        }
    }

    pub fn error(status: u16, headers: Vec<(&'static str, String)>) -> Reply {
        Reply {
            status,
            headers,
            body: json!({"error": {"message": "nope", "type": "test"}}).to_string(),
        }
    }
}

/// What the server saw of one request.
pub struct Recorded {
    pub path: String,
    pub body: Value,
}

pub struct Mock {
    replies: Mutex<VecDeque<Reply>>,
    pub requests: Mutex<Vec<Recorded>>,
}

impl Mock {
    /// Body of the nth request.
    pub fn body(&self, index: usize) -> Value {
        self.requests.lock().unwrap()[index].body.clone()
    }

    pub fn path(&self, index: usize) -> String {
        self.requests.lock().unwrap()[index].path.clone()
    }
}

/// Serves `replies` in order on an ephemeral port; returns its base URL.
pub async fn serve(replies: Vec<Reply>) -> (String, Arc<Mock>) {
    let mock = Arc::new(Mock {
        replies: Mutex::new(replies.into()),
        requests: Mutex::new(vec![]),
    });
    let app = Router::new().fallback(answer).with_state(mock.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1/", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (base, mock)
}

async fn answer(State(mock): State<Arc<Mock>>, uri: Uri, body: Bytes) -> Response {
    mock.requests.lock().unwrap().push(Recorded {
        path: uri.path().to_owned(),
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    });
    let reply = mock.replies.lock().unwrap().pop_front();
    let Some(reply) = reply else {
        return Response::builder()
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .body("no canned reply left".into())
            .unwrap();
    };
    let mut response = Response::builder().status(reply.status);
    for (name, value) in reply.headers {
        response = response.header(
            HeaderName::from_static(name),
            HeaderValue::from_str(&value).unwrap(),
        );
    }
    response.body(reply.body.into()).unwrap()
}

pub fn client(protocol: Protocol, base_url: &str) -> GenaiClient {
    GenaiClient::new(&Endpoint {
        protocol,
        base_url: base_url.to_owned(),
        api_key: "test-key".to_owned(),
        model: "test-model".to_owned(),
    })
    .unwrap()
}

pub fn request(messages: Vec<Message>) -> ModelRequest {
    ModelRequest {
        system: "Be brief.".to_owned(),
        messages,
        tools: vec![ToolSpec {
            name: "echo".to_owned(),
            description: "Echoes".to_owned(),
            parameters: json!({"type": "object", "properties": {"v": {"type": "integer"}}}),
        }],
        effort: None,
        max_output: Some(512),
    }
}

/// Every event of one request, up to and including the terminal one.
pub async fn run(client: &GenaiClient, request: ModelRequest) -> Vec<ModelEvent> {
    let mut rx = client.stream(request);
    let mut events = vec![];
    while let Some(event) = rx.recv().await {
        let last = matches!(event, ModelEvent::Done { .. } | ModelEvent::Failed(_));
        events.push(event);
        if last {
            break;
        }
    }
    events
}

/// The assistant message of a successful request.
pub fn done(events: &[ModelEvent]) -> (&Message, &meepo_agent::Usage, meepo_agent::Stop) {
    match events.last() {
        Some(ModelEvent::Done {
            message,
            usage,
            stop,
        }) => (message, usage, *stop),
        other => panic!("expected Done, got {other:?}"),
    }
}

pub fn parts(message: &Message) -> &[Part] {
    match message {
        Message::Assistant { parts, .. } => parts,
        other => panic!("expected an assistant message, got {other:?}"),
    }
}

/// `data:` lines of an event stream, each followed by a blank line.
pub fn data_lines(chunks: &[Value]) -> String {
    chunks.iter().map(|c| format!("data: {c}\n\n")).collect()
}

/// Events with names, as Anthropic sends them.
pub fn named_events(events: &[(&str, Value)]) -> String {
    events
        .iter()
        .map(|(name, data)| format!("event: {name}\ndata: {data}\n\n"))
        .collect()
}
