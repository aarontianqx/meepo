//! The model registry: spaces own endpoint credentials, model entries own capabilities.

use meepo_core::DomainError;
use meepo_protocol::dispatch::ModelKind;
use meepo_protocol::limits::MIN_CONTEXT_WINDOW;
use meepo_protocol::reasoning::ReasoningEffort;
use serde::{Deserialize, Serialize};

/// Longest registry id; ids are chosen by the administrator and appear in URLs.
const MAX_ID_LEN: usize = 64;

/// A provider as the console sees it: the key is never part of it.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderView {
    pub id: String,
    pub name: String,
    pub kind: ModelKind,
    pub base_url: String,
    /// Only included in the owning space's settings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_api_key: Option<bool>,
    pub model_count: u32,
}

/// An upsert of a provider.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ProviderInput {
    pub id: String,
    pub name: String,
    pub kind: ModelKind,
    pub base_url: String,
}

/// Bind the secret to the exact endpoint the owner reviewed.
#[derive(schemars::JsonSchema, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ProviderKeyInput {
    pub kind: ModelKind,
    pub base_url: String,
    pub api_key: String,
}

/// What a model can do. All of it is stored: nothing is guessed at run time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capabilities {
    pub image_input: bool,
    pub context_window: u32,
    pub max_tokens: u32,
    pub reasoning_efforts: Vec<ReasoningEffort>,
    pub default_effort: Option<ReasoningEffort>,
}

/// A model entry as the console sees it: no endpoint, no credentials.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelOption {
    pub id: String,
    pub provider_id: String,
    pub provider_name: String,
    /// The upstream model identifier.
    pub model: String,
    pub image_input: bool,
    pub context_window: u32,
    pub max_tokens: u32,
    pub reasoning_efforts: Vec<ReasoningEffort>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<ReasoningEffort>,
    pub is_default: bool,
}

/// An upsert of a model entry. An omitted capability is suggested from the model name on create
/// and keeps its stored value on update.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ModelInput {
    pub id: String,
    pub provider_id: String,
    pub model: String,
    #[serde(default)]
    pub image_input: Option<bool>,
    #[serde(default)]
    pub context_window: Option<u32>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub reasoning_efforts: Option<Vec<ReasoningEffort>>,
    #[serde(default)]
    pub default_effort: Option<ReasoningEffort>,
    /// `true` makes this the registry default; the first model registered is the default anyway.
    #[serde(default)]
    pub is_default: Option<bool>,
}

/// A space's choice: a model, a thinking level, or both.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ModelChoice {
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub thinking_level: Option<ReasoningEffort>,
}

/// The capabilities a new entry starts with when its model name is recognised.
pub fn suggest_capabilities(model: &str) -> Capabilities {
    let reasoning = |context_window, default| Capabilities {
        image_input: true,
        context_window,
        max_tokens: 128_000,
        reasoning_efforts: vec![
            ReasoningEffort::Low,
            ReasoningEffort::High,
            ReasoningEffort::Max,
        ],
        default_effort: Some(default),
    };
    if model.starts_with("kimi-k") {
        reasoning(1_048_576, ReasoningEffort::Max)
    } else if model.starts_with("gpt-5.6") {
        reasoning(1_050_000, ReasoningEffort::High)
    } else {
        Capabilities {
            image_input: false,
            context_window: 128_000,
            max_tokens: 16_384,
            reasoning_efforts: vec![],
            default_effort: None,
        }
    }
}

/// The capabilities an upsert results in: the input over the stored ones (or the suggestion for
/// a new entry), checked as a whole.
pub fn merge_capabilities(
    stored: Option<Capabilities>,
    input: &ModelInput,
) -> Result<Capabilities, DomainError> {
    let base = stored.unwrap_or_else(|| suggest_capabilities(&input.model));
    let reasoning_efforts = input
        .reasoning_efforts
        .clone()
        .unwrap_or(base.reasoning_efforts);
    // A stored default that the new strengths no longer include is dropped, not kept dangling.
    let default_effort = input.default_effort.or_else(|| {
        base.default_effort
            .filter(|d| reasoning_efforts.contains(d))
    });
    let merged = Capabilities {
        image_input: input.image_input.unwrap_or(base.image_input),
        context_window: input.context_window.unwrap_or(base.context_window),
        max_tokens: input.max_tokens.unwrap_or(base.max_tokens),
        reasoning_efforts,
        default_effort,
    };
    validate_capabilities(&merged)?;
    Ok(merged)
}

fn validate_capabilities(c: &Capabilities) -> Result<(), DomainError> {
    let invalid = |why: String| Err(DomainError::Validation(why));
    if c.context_window < MIN_CONTEXT_WINDOW {
        return invalid(format!(
            "contextWindow must be at least {MIN_CONTEXT_WINDOW} tokens"
        ));
    }
    if c.max_tokens == 0 || c.max_tokens >= c.context_window {
        return invalid("maxTokens must be positive and below contextWindow".to_owned());
    }
    let unique = c
        .reasoning_efforts
        .iter()
        .enumerate()
        .all(|(i, e)| !c.reasoning_efforts[..i].contains(e));
    if !unique {
        return invalid("reasoningEfforts must not repeat a strength".to_owned());
    }
    match (c.reasoning_efforts.is_empty(), c.default_effort) {
        (true, None) => Ok(()),
        (true, Some(_)) => invalid("defaultEffort needs a reasoning model".to_owned()),
        (false, None) => invalid("defaultEffort is required with reasoningEfforts".to_owned()),
        (false, Some(d)) if c.reasoning_efforts.contains(&d) => Ok(()),
        (false, Some(_)) => invalid("defaultEffort must be one of reasoningEfforts".to_owned()),
    }
}

/// Rejects a provider the server could not call: a blank name, a malformed id or a base URL that
/// is not http or https.
pub fn validate_provider(input: &ProviderInput) -> Result<(), DomainError> {
    validate_id("provider id", &input.id)?;
    if input.name.trim().is_empty() {
        return Err(DomainError::Validation(
            "a provider name must not be blank".to_owned(),
        ));
    }
    let host = input
        .base_url
        .strip_prefix("https://")
        .or_else(|| input.base_url.strip_prefix("http://"));
    if host.is_none_or(|rest| rest.is_empty() || rest.starts_with('/')) {
        return Err(DomainError::Validation(
            "baseUrl must be an http or https URL".to_owned(),
        ));
    }
    Ok(())
}

/// Rejects a model entry whose ids or upstream name are malformed.
pub fn validate_model_ids(input: &ModelInput) -> Result<(), DomainError> {
    validate_id("model id", &input.id)?;
    if input.model.trim().is_empty() {
        return Err(DomainError::Validation(
            "the upstream model name must not be blank".to_owned(),
        ));
    }
    Ok(())
}

fn validate_id(what: &str, id: &str) -> Result<(), DomainError> {
    let ok = !id.is_empty()
        && id.len() <= MAX_ID_LEN
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(())
    } else {
        Err(DomainError::Validation(format!(
            "a {what} is 1-{MAX_ID_LEN} characters of letters, digits, '-', '_' or '.'"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(model: &str) -> ModelInput {
        ModelInput {
            id: "m".to_owned(),
            provider_id: "p".to_owned(),
            model: model.to_owned(),
            image_input: None,
            context_window: None,
            max_tokens: None,
            reasoning_efforts: None,
            default_effort: None,
            is_default: None,
        }
    }

    #[test]
    fn a_new_entry_starts_from_the_name_based_suggestion() {
        let kimi = merge_capabilities(None, &input("kimi-k3-example")).unwrap();
        assert_eq!(kimi.context_window, 1_048_576);
        assert_eq!(kimi.default_effort, Some(ReasoningEffort::Max));
        assert!(kimi.image_input);

        let other = merge_capabilities(None, &input("some-model")).unwrap();
        assert_eq!(other.context_window, 128_000);
        assert_eq!(other.max_tokens, 16_384);
        assert!(other.reasoning_efforts.is_empty());
    }

    #[test]
    fn an_edit_keeps_what_it_omits() {
        let stored = merge_capabilities(None, &input("kimi-k3-example")).unwrap();
        let mut edit = input("kimi-k3-example");
        edit.max_tokens = Some(64_000);
        let merged = merge_capabilities(Some(stored.clone()), &edit).unwrap();
        assert_eq!(merged.max_tokens, 64_000);
        assert_eq!(merged.context_window, stored.context_window);
        assert_eq!(merged.reasoning_efforts, stored.reasoning_efforts);
    }

    #[test]
    fn narrowing_the_strengths_drops_a_default_they_no_longer_include() {
        let stored = merge_capabilities(None, &input("kimi-k3-example")).unwrap();
        let mut edit = input("kimi-k3-example");
        edit.reasoning_efforts = Some(vec![ReasoningEffort::Low, ReasoningEffort::High]);
        let error = merge_capabilities(Some(stored), &edit).unwrap_err();
        assert!(error.to_string().contains("defaultEffort is required"));

        edit.default_effort = Some(ReasoningEffort::High);
        let stored = merge_capabilities(None, &input("kimi-k3-example")).unwrap();
        assert_eq!(
            merge_capabilities(Some(stored), &edit)
                .unwrap()
                .default_effort,
            Some(ReasoningEffort::High)
        );
    }

    #[test]
    fn capabilities_that_contradict_each_other_are_refused() {
        let refused = |edit: ModelInput| merge_capabilities(None, &edit).unwrap_err().to_string();

        let mut small = input("m");
        small.context_window = Some(1000);
        assert!(refused(small).contains("at least 4096"));

        let mut big_output = input("m");
        big_output.max_tokens = Some(128_000);
        assert!(refused(big_output).contains("below contextWindow"));

        let mut repeated = input("m");
        repeated.reasoning_efforts = Some(vec![ReasoningEffort::Low, ReasoningEffort::Low]);
        repeated.default_effort = Some(ReasoningEffort::Low);
        assert!(refused(repeated).contains("repeat"));

        let mut stray_default = input("m");
        stray_default.default_effort = Some(ReasoningEffort::Low);
        assert!(refused(stray_default).contains("needs a reasoning model"));

        let mut outside = input("m");
        outside.reasoning_efforts = Some(vec![ReasoningEffort::Low]);
        outside.default_effort = Some(ReasoningEffort::Max);
        assert!(refused(outside).contains("one of reasoningEfforts"));
    }

    fn provider(base_url: &str) -> ProviderInput {
        ProviderInput {
            id: "p".to_owned(),
            name: "Provider".to_owned(),
            kind: ModelKind::Openai,
            base_url: base_url.to_owned(),
        }
    }

    #[test]
    fn a_provider_needs_an_http_endpoint() {
        assert!(validate_provider(&provider("https://api.example.com/v1")).is_ok());
        assert!(validate_provider(&provider("http://127.0.0.1:9000")).is_ok());
        for bad in ["ftp://x", "api.example.com", "https://", "https:///v1"] {
            assert!(validate_provider(&provider(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn ids_are_short_and_url_safe() {
        assert!(validate_id("id", "kimi-k3.fast_1").is_ok());
        for bad in ["", "a/b", "has space", &"x".repeat(65)] {
            assert!(validate_id("id", bad).is_err(), "{bad:?}");
        }
    }
}
