//! JSON-RPC 2.0 framing: parsing incoming text frames and encoding outgoing ones.

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::error::{ErrorData, ErrorReason};
use crate::method::{Notification, Request};

pub const PARSE_ERROR: i32 = -32700;
pub const INVALID_REQUEST: i32 = -32600;
pub const METHOD_NOT_FOUND: i32 = -32601;
pub const INVALID_PARAMS: i32 = -32602;
pub const INTERNAL_ERROR: i32 = -32603;

/// Correlates a response with its request.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum RequestId {
    Number(i64),
    String(String),
}

/// A JSON-RPC error object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<ErrorData>,
}

impl RpcError {
    /// An application error with a stable reason.
    pub fn new(reason: ErrorReason, message: impl Into<String>) -> RpcError {
        let retryable = matches!(reason, ErrorReason::Unavailable | ErrorReason::RateLimited);
        RpcError {
            code: reason.code(),
            message: message.into(),
            data: Some(ErrorData {
                reason,
                retryable,
                detail: None,
            }),
        }
    }

    /// Attaches domain details.
    pub fn with_detail(mut self, detail: Value) -> RpcError {
        if let Some(data) = &mut self.data {
            data.detail = Some(detail);
        }
        self
    }

    /// The reason of an application error, if this is one.
    pub fn reason(&self) -> Option<ErrorReason> {
        self.data.as_ref().map(|data| data.reason)
    }

    fn standard(code: i32, message: impl Into<String>) -> RpcError {
        RpcError {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn parse_error(message: impl Into<String>) -> RpcError {
        RpcError::standard(PARSE_ERROR, message)
    }

    pub fn invalid_request(message: impl Into<String>) -> RpcError {
        RpcError::standard(INVALID_REQUEST, message)
    }

    pub fn method_not_found(method: &str) -> RpcError {
        RpcError::standard(METHOD_NOT_FOUND, format!("unknown method `{method}`"))
    }

    pub fn invalid_params(message: impl Into<String>) -> RpcError {
        RpcError::standard(INVALID_PARAMS, message)
    }

    pub fn internal(message: impl Into<String>) -> RpcError {
        RpcError::standard(INTERNAL_ERROR, message)
    }
}

/// One incoming JSON-RPC message, with its payload still untyped.
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    Request {
        id: RequestId,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    /// `id` is `None` when the peer could not even read the request's id.
    Response {
        id: Option<RequestId>,
        outcome: Result<Value, RpcError>,
    },
}

impl Frame {
    /// Parses one text frame. The error is what to send back to the peer (with a `null` id).
    pub fn parse(text: &str) -> Result<Frame, RpcError> {
        let value: Value =
            serde_json::from_str(text).map_err(|e| RpcError::parse_error(e.to_string()))?;
        let Value::Object(mut object) = value else {
            return Err(RpcError::invalid_request("a frame must be a JSON object"));
        };
        if object.remove("jsonrpc") != Some(Value::String("2.0".to_owned())) {
            return Err(RpcError::invalid_request("`jsonrpc` must be \"2.0\""));
        }
        let id = match object.remove("id") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(value) => Some(Some(serde_json::from_value::<RequestId>(value).map_err(
                |_| RpcError::invalid_request("`id` must be a string or integer"),
            )?)),
        };
        match (object.remove("method"), id) {
            (Some(Value::String(method)), Some(Some(id))) => Ok(Frame::Request {
                id,
                method,
                params: object.remove("params").unwrap_or(Value::Null),
            }),
            (Some(Value::String(method)), None) => Ok(Frame::Notification {
                method,
                params: object.remove("params").unwrap_or(Value::Null),
            }),
            (Some(_), _) => Err(RpcError::invalid_request("invalid `method` or `id`")),
            (None, Some(id)) => parse_response(id, &mut object),
            (None, None) => Err(RpcError::invalid_request(
                "neither a request nor a response",
            )),
        }
    }

    /// Decodes this frame's params into `T`; a mismatch is the `invalid_params` error to return.
    pub fn decode_params<T: DeserializeOwned>(params: Value) -> Result<T, RpcError> {
        serde_json::from_value(params).map_err(|e| RpcError::invalid_params(e.to_string()))
    }
}

fn parse_response(
    id: Option<RequestId>,
    object: &mut Map<String, Value>,
) -> Result<Frame, RpcError> {
    let outcome = match (object.remove("result"), object.remove("error")) {
        (Some(result), None) => Ok(result),
        (None, Some(error)) => Err(serde_json::from_value::<RpcError>(error)
            .map_err(|_| RpcError::invalid_request("malformed `error`"))?),
        _ => {
            return Err(RpcError::invalid_request(
                "a response has exactly one of result or error",
            ));
        }
    };
    Ok(Frame::Response { id, outcome })
}

/// Encodes a request frame for `R`.
pub fn encode_request<R: Request>(id: &RequestId, params: &R::Params) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "method": R::METHOD, "params": params }).to_string()
}

/// Encodes a notification frame for `N`.
pub fn encode_notification<N: Notification>(params: &N::Params) -> String {
    json!({ "jsonrpc": "2.0", "method": N::METHOD, "params": params }).to_string()
}

/// Encodes a successful response.
pub fn encode_success<T: Serialize>(id: &RequestId, result: &T) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string()
}

/// Encodes an error response; `id` is `None` when the request could not be read.
pub fn encode_failure(id: Option<&RequestId>, error: &RpcError) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "error": error }).to_string()
}
