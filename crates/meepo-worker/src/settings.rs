//! How the model of one run is driven, derived from its dispatch.

use meepo_agent::{AgentSettings, Effort};
use meepo_protocol::dispatch::ModelConfig;
use meepo_protocol::reasoning::ReasoningEffort;

/// How the model of one run is driven.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tuning {
    pub effort: Option<Effort>,
    pub max_output: u32,
}

/// The tuning for a dispatched model. `worker_default` is the worker's own thinking
/// level, used when the space chose none.
pub fn tuning(model: &ModelConfig, worker_default: Option<ReasoningEffort>) -> Tuning {
    Tuning {
        effort: effective_effort(model, worker_default),
        max_output: model.max_tokens,
    }
}

impl Tuning {
    /// Agent settings with `system` as the system prompt.
    pub fn settings(self, system: String) -> AgentSettings {
        AgentSettings {
            system,
            effort: self.effort,
            max_output: self.max_output,
        }
    }
}

/// The space's choice, else the worker's default, else the model's own default; each only when the
/// model supports it. None for a model that does not reason, because sending an effort to it is
/// an error.
fn effective_effort(
    model: &ModelConfig,
    worker_default: Option<ReasoningEffort>,
) -> Option<Effort> {
    let supported = |effort: &ReasoningEffort| model.reasoning_efforts.contains(effort);
    let chosen = model
        .thinking_level
        .filter(supported)
        .or(worker_default.filter(supported))
        .or(model.default_effort.filter(supported))?;
    Some(match chosen {
        ReasoningEffort::Low => Effort::Low,
        ReasoningEffort::High => Effort::High,
        ReasoningEffort::Max => Effort::Max,
    })
}

#[cfg(test)]
mod tests {
    use meepo_protocol::dispatch::ModelKind;

    use super::*;

    fn model(
        supported: &[ReasoningEffort],
        thinking: Option<ReasoningEffort>,
        default: Option<ReasoningEffort>,
    ) -> ModelConfig {
        ModelConfig {
            kind: ModelKind::Openai,
            base_url: "http://localhost".to_owned(),
            api_key: "k".to_owned(),
            model: "m".to_owned(),
            context_window: 8192,
            max_tokens: 1024,
            reasoning_efforts: supported.to_vec(),
            default_effort: default,
            thinking_level: thinking,
            image_input: false,
        }
    }

    #[test]
    fn the_space_choice_wins_when_the_model_supports_it() {
        use ReasoningEffort::{High, Low, Max};
        let both = [Low, High, Max];
        let chosen = model(&both, Some(Max), Some(Low));
        assert_eq!(effective_effort(&chosen, None), Some(Effort::Max));
    }

    #[test]
    fn an_unsupported_choice_falls_back_to_the_model_default() {
        use ReasoningEffort::{High, Low, Max};
        let chosen = model(&[Low, High], Some(Max), Some(High));
        assert_eq!(effective_effort(&chosen, None), Some(Effort::High));
    }

    #[test]
    fn the_worker_default_sits_between_the_space_choice_and_the_model_default() {
        use ReasoningEffort::{High, Low, Max};
        let both = [Low, High, Max];
        let none_chosen = model(&both, None, Some(Low));
        assert_eq!(
            effective_effort(&none_chosen, Some(High)),
            Some(Effort::High)
        );
        let chosen = model(&both, Some(Max), Some(Low));
        assert_eq!(effective_effort(&chosen, Some(High)), Some(Effort::Max));
        let unsupported = model(&[Low], None, Some(Low));
        assert_eq!(effective_effort(&unsupported, Some(Max)), Some(Effort::Low));
    }

    #[test]
    fn a_model_that_does_not_reason_gets_no_effort() {
        let chosen = model(&[], Some(ReasoningEffort::High), None);
        assert_eq!(effective_effort(&chosen, None), None);
    }
}
