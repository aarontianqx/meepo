//! Small acknowledgements shared by the console routes and schema export.

use schemars::JsonSchema;
use serde::Serialize;

#[derive(Serialize, JsonSchema)]
pub(super) struct DeleteResponse {
    pub(super) deleted: bool,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct RevokeResponse {
    pub(super) revoked: bool,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct RemoveMemberResponse {
    pub(super) removed: bool,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct TransferOwnerResponse {
    pub(super) transferred: bool,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct BindChatsResponse {
    pub(super) saved: bool,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct AbortResponse {
    pub(super) interrupted: bool,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct DeleteMemoryResponse {
    pub(super) deleted: bool,
    pub(super) revision: u64,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct TokenResponse {
    pub(super) token: String,
}
