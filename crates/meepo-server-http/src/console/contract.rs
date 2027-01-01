//! Only public REST views and accepted input bodies belong in the browser contract.

use meepo_core::{
    EnrollmentRecord, MAX_TICKET_ATTEMPTS, MemoryEntry, MemoryMetadata, MemorySearchHit,
    QuotedMessage, RunView, Schedule, ScheduleItem, Session, SessionEvent, SpaceMember, Ticket,
    WorkerNode,
};
use meepo_protocol::{limits::MIN_CONTEXT_WINDOW, reasoning::REASONING_EFFORTS};
use meepo_server_domain::{
    Channel, ChannelInput, ChannelPatch, IssuedEnrollment, MEMORY_MAX_ENTRIES, Me, MemoryWindow,
    MemoryWriteInput, ModelChoice, ModelInput, ModelOption, NewSpace, NewTicket, PostedTurn,
    ProviderInput, ProviderKeyInput, ProviderView, SessionItem, SessionPage, SpaceOverview,
    SpaceUpdate, SpaceUsage, SpaceView, TicketAttempt,
};
use schemars::generate::SchemaSettings;
use serde_json::{Value, json};

use super::{
    HealthStatus,
    admin::Instructions,
    people::IssueBody,
    sessions::EVENTS_PAGE,
    tickets::{ScheduleBody, ScheduleChangeBody},
};

/// Responses use serialization rules (including omitted fields), inputs use deserialization
/// rules (including defaults). Shared enums have the same representation in both directions.
pub fn console_contract() -> Value {
    macro_rules! register {
        ($generator:ident, $($ty:ty),* $(,)?) => { $( $generator.subschema_for::<$ty>(); )* };
    }
    let mut response = SchemaSettings::draft2020_12()
        .for_serialize()
        .into_generator();
    register!(
        response,
        meepo_server_domain::access::Dashboard,
        meepo_server_domain::extensions::ExtensionView,
        meepo_server_domain::events::EventSource,
        HealthStatus,
        crate::error::ErrorPayload,
        super::response::TokenResponse,
        super::response::DeleteResponse,
        super::response::RevokeResponse,
        super::response::RemoveMemberResponse,
        super::response::TransferOwnerResponse,
        super::response::BindChatsResponse,
        super::response::AbortResponse,
        super::response::DeleteMemoryResponse,
        Me,
        SpaceView,
        SpaceUsage,
        SpaceMember,
        meepo_server_domain::RetrievalSettings,
        WorkerNode,
        EnrollmentRecord,
        IssuedEnrollment,
        Session,
        SessionItem,
        meepo_server_domain::windows::WindowInfo,
        meepo_server_domain::windows::WindowChange,
        meepo_server_domain::windows::Handover,
        SessionPage,
        SpaceOverview,
        SessionEvent,
        super::sessions::RunActivity,
        RunView,
        PostedTurn,
        Ticket,
        TicketAttempt,
        Schedule,
        ScheduleItem,
        MemoryMetadata,
        MemoryEntry,
        MemoryWindow,
        MemorySearchHit,
        ProviderView,
        ModelOption,
        Channel,
        Instructions,
        QuotedMessage
    );
    let mut request = SchemaSettings::draft2020_12().into_generator();
    register!(
        request,
        meepo_server_domain::access::Change,
        meepo_server_domain::extensions::BindingInput,
        meepo_server_domain::events::EventUpdate,
        NewSpace,
        SpaceUpdate,
        ModelChoice,
        IssueBody,
        meepo_server_domain::MaintenanceChange,
        NewTicket,
        meepo_server_domain::RetrievalChange,
        ScheduleBody,
        ScheduleChangeBody,
        MemoryWriteInput,
        ProviderInput,
        ProviderKeyInput,
        ModelInput,
        ChannelInput,
        ChannelPatch
    );
    let mut definitions = request.take_definitions(true);
    definitions.extend(response.take_definitions(true));
    json!({
        "definitions": definitions,
        "constants": {
            "EVENTS_PAGE": EVENTS_PAGE,
            "MAX_TICKET_ATTEMPTS": MAX_TICKET_ATTEMPTS,
            "MEMORY_MAX_ENTRIES": MEMORY_MAX_ENTRIES,
            "MIN_CONTEXT_WINDOW": MIN_CONTEXT_WINDOW,
            "REASONING_EFFORTS": REASONING_EFFORTS,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::console_contract;

    #[test]
    fn secrets_and_internal_run_state_stay_out_of_response_schemas() {
        let contract = console_contract();
        let definitions = &contract["definitions"];
        for (view, private) in [
            ("ProviderView", "apiKey"),
            ("Channel", "appSecret"),
            ("RunView", "prompt"),
            ("TicketAttempt", "prompt"),
            ("EnrollmentRecord", "token"),
        ] {
            let properties = &definitions[view]["properties"];
            assert!(properties.get("id").is_some(), "missing view {view}");
            assert!(
                properties.get(private).is_none(),
                "{view} exposes {private}"
            );
        }
        assert!(
            definitions["IssuedEnrollment"]["properties"]
                .get("token")
                .is_some()
        );
    }
}
