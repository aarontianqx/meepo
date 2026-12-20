//! Space membership: the only authorization data Meepo owns.

use serde::{Deserialize, Serialize};

#[derive(schemars::JsonSchema, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpaceRole {
    Owner,
    Operator,
    Member,
}

impl SpaceRole {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            SpaceRole::Owner => "owner",
            SpaceRole::Member => "member",
            SpaceRole::Operator => "operator",
        }
    }

    pub fn parse(name: &str) -> Option<SpaceRole> {
        match name {
            "owner" => Some(SpaceRole::Owner),
            "member" => Some(SpaceRole::Member),
            "operator" => Some(SpaceRole::Operator),
            _ => None,
        }
    }
}

/// One user's place in one space.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpaceMember {
    pub space_id: String,
    pub user_id: String,
    pub role: SpaceRole,
    pub created_at: i64,
}
