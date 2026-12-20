//! Questions an agent puts to the people in its window: validation, the card, the first valid
//! answer winning, expiry, and the wake-up turn that carries the outcome back to the agent.
//!
//! A question is a state machine in the store (`open` ends in exactly one other state). The
//! effects of an ending, rewriting the card and waking the agent, are recorded as owed in the
//! same transaction, performed right after, and retried by [`QuestionService::sweep`] until
//! they succeed, so a crash or an offline channel never loses one.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use meepo_core::{
    Clock, DomainError, Question, QuestionAnswer, QuestionOption, QuestionStatus, SessionKind,
    SessionStatus, new_id,
};
use meepo_protocol::tool::{ServerToolSpec, ToolAvailability, ToolEffect};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Notify;

use crate::limits::SlidingLimit;
use crate::platform::{CardTarget, Platforms};
use crate::ports::{ChatMessage, Effect, QuestionEffects, Resolution, RunContext, Store};
use crate::server_tools::ServerTool;

const MAX_PROMPT_CHARS: usize = 500;
const MIN_OPTIONS: usize = 2;
const MAX_OPTIONS: usize = 6;
const MAX_LABEL_CHARS: usize = 40;
const MAX_DESCRIPTION_CHARS: usize = 100;
/// The longest free-text answer.
pub const MAX_OTHER_CHARS: usize = 500;
const DEFAULT_TIMEOUT_MINUTES: i64 = 1440;
const MAX_TIMEOUT_MINUTES: i64 = 10_080;
const QUESTIONS_PER_HOUR: usize = 10;
const HOUR_MS: i64 = 60 * 60 * 1000;
const MINUTE_MS: i64 = 60 * 1000;
/// How long an answer waits for a question whose card is on screen but not yet recorded.
const RECORD_WAIT: Duration = Duration::from_secs(10);
const RECORD_POLL: Duration = Duration::from_millis(50);

/// What the person chose on the card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// Indexes into the question's options.
    pub option_indexes: Vec<usize>,
    pub other: Option<String>,
}

/// Who answered, and what.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnswerInput {
    pub question_id: String,
    pub operator_open_id: String,
    pub operator_name: String,
    pub selection: Selection,
}

/// Why an answer was not taken. The question stays open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    NothingChosen,
    BadOption,
    TooManyChoices,
    OtherNotAllowed,
    OtherTooLong,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerOutcome {
    /// This answer settled the question.
    Accepted,
    /// The question already ended (or never existed): its status, `None` when unknown.
    Settled(Option<QuestionStatus>),
    Rejected(Rejection),
}

/// The question service over the store and the platforms.
pub struct QuestionService {
    store: Arc<dyn Store>,
    platforms: Arc<Platforms>,
    /// Wakes the dispatch loop when an answer queued a turn.
    wake: Arc<Notify>,
    clock: Arc<dyn Clock>,
    limit: SlidingLimit,
    /// Questions whose effects are being performed, so the sweep does not race the first try.
    busy: Mutex<HashSet<String>>,
    /// Questions whose card is posted or being posted and that are not recorded yet.
    posting: Mutex<HashSet<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AskArgs {
    question: String,
    options: Vec<OptionArg>,
    #[serde(default)]
    multi_select: bool,
    #[serde(default)]
    allow_other: bool,
    timeout_minutes: Option<i64>,
}

#[derive(Deserialize)]
struct OptionArg {
    label: String,
    description: Option<String>,
}

impl QuestionService {
    pub fn new(
        store: Arc<dyn Store>,
        platforms: Arc<Platforms>,
        wake: Arc<Notify>,
        clock: Arc<dyn Clock>,
    ) -> QuestionService {
        QuestionService {
            store,
            platforms,
            wake,
            clock,
            limit: SlidingLimit::new(QUESTIONS_PER_HOUR, HOUR_MS),
            busy: Mutex::new(HashSet::new()),
            posting: Mutex::new(HashSet::new()),
        }
    }

    /// Posts a question card for the run's session and records the question. The tool result
    /// tells the model to end its turn: the answer arrives as the next message.
    async fn ask(self: &Arc<Self>, ctx: &RunContext, args: Value) -> Result<Value, DomainError> {
        let args: AskArgs = serde_json::from_value(args)
            .map_err(|e| DomainError::Validation(format!("invalid arguments: {e}")))?;
        let session_id = ctx.session_id.as_deref().ok_or_else(|| {
            DomainError::Validation("Questions can only be asked from a session".to_owned())
        })?;
        if ctx.call_key.is_empty() {
            return Err(DomainError::Validation(
                "idempotencyKey is required".to_owned(),
            ));
        }
        let key = format!("{}:{}", ctx.run_id, ctx.call_key);
        if let Some(existing) = self.store.question_by_key(&key).await? {
            return Ok(ask_result(&existing));
        }
        let draft = validate(&args)?;

        let session = self.store.get_session(session_id).await?;
        if session.status == SessionStatus::Closed {
            return Err(DomainError::Conflict("The session is closed".to_owned()));
        }
        let channel_id = session.channel_id.clone().ok_or_else(|| {
            DomainError::Validation("The session does not belong to an IM channel".to_owned())
        })?;
        let anchor = session.anchor_message_id.clone().ok_or_else(|| {
            DomainError::Validation("The session has no message to reply under".to_owned())
        })?;
        let now = self.clock.now_ms();
        if !self.limit.try_hit(&session.id, now) {
            return Err(DomainError::Validation(format!(
                "ask_user_question limit reached: at most {QUESTIONS_PER_HOUR} questions per hour"
            )));
        }

        let mut question = Question {
            id: new_id("q"),
            session_id: session.id.clone(),
            run_id: ctx.run_id.clone(),
            idempotency_key: key,
            prompt: draft.prompt,
            options: draft.options,
            multi_select: draft.multi_select,
            allow_other: draft.allow_other,
            status: QuestionStatus::Open,
            created_at: now,
            expires_at: now + draft.timeout_minutes * MINUTE_MS,
            resolved_at: None,
            answer: None,
            card_id: String::new(),
            card_message_id: String::new(),
        };
        // The card goes out before the question is recorded: a refused post leaves nothing
        // open that nobody can see. The uuid makes a retry after a crash reuse the card. An
        // answer that arrives in between waits (see `recorded`).
        let platform = self.platforms.get(&channel_id)?;
        self.posting_set().insert(question.id.clone());
        let posted = platform
            .post_question(
                &CardTarget {
                    anchor_message_id: anchor,
                    in_thread: session.kind == SessionKind::Thread,
                },
                &question,
                &card_uuid(&question.idempotency_key),
            )
            .await;
        let superseded = match posted {
            Ok(posted) => {
                question.card_id = posted.card_id;
                question.card_message_id = posted.message_id;
                self.store.open_question(question.clone(), now).await
            }
            Err(error) => Err(error),
        };
        self.posting_set().remove(&question.id);
        let superseded = superseded?;
        for old in superseded {
            self.settle_later(old, true, false);
        }
        Ok(ask_result(&question))
    }

    /// Takes a person's answer from the card. The first valid answer wins.
    pub async fn answer(
        self: &Arc<Self>,
        input: AnswerInput,
    ) -> Result<AnswerOutcome, DomainError> {
        let Some(question) = self.recorded(&input.question_id).await? else {
            return Ok(AnswerOutcome::Settled(None));
        };
        if question.status != QuestionStatus::Open {
            return Ok(AnswerOutcome::Settled(Some(question.status)));
        }
        let now = self.clock.now_ms();
        let answer = match build_answer(&question, &input, now) {
            Ok(answer) => answer,
            Err(rejection) => return Ok(AnswerOutcome::Rejected(rejection)),
        };
        match self
            .store
            .resolve_question(&question.id, Resolution::Answered(answer), now)
            .await?
        {
            Some(resolved) => {
                self.settle_later(resolved, true, true);
                Ok(AnswerOutcome::Accepted)
            }
            None => {
                let status = self.store.question(&question.id).await?.map(|q| q.status);
                Ok(AnswerOutcome::Settled(status))
            }
        }
    }

    /// The question, waiting while its card is posted but the question is not recorded yet: a
    /// person can press a button in that moment, and it must not read as an unknown question.
    async fn recorded(&self, id: &str) -> Result<Option<Question>, DomainError> {
        let deadline = tokio::time::Instant::now() + RECORD_WAIT;
        loop {
            // Checked before the lookup: a question recorded between the two is then found.
            let posting = self.posting_set().contains(id);
            let question = self.store.question(id).await?;
            if question.is_some() || !posting || tokio::time::Instant::now() >= deadline {
                return Ok(question);
            }
            tokio::time::sleep(RECORD_POLL).await;
        }
    }

    fn posting_set(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.posting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A person wrote in the window: the open question there is moot. Called before the message
    /// becomes a turn, so the agent reads the message, not an answer.
    pub async fn supersede_open(self: &Arc<Self>, session_id: &str) -> Result<(), DomainError> {
        let ended = self
            .store
            .supersede_open_question(session_id, self.clock.now_ms())
            .await?;
        if let Some(question) = ended {
            self.settle_later(question, true, false);
        }
        Ok(())
    }

    /// One pass of housekeeping: ends expired questions and those of closed sessions, and
    /// performs the effects still owed.
    pub async fn sweep(self: &Arc<Self>) -> Result<(), DomainError> {
        let now = self.clock.now_ms();
        for question in self.store.expired_questions(now).await? {
            if let Some(ended) = self
                .store
                .resolve_question(&question.id, Resolution::Expired, now)
                .await?
            {
                self.settle_later(ended, true, true);
            }
        }
        for question in self.store.questions_of_closed_sessions().await? {
            if let Some(ended) = self
                .store
                .resolve_question(&question.id, Resolution::Cancelled, now)
                .await?
            {
                self.settle_later(ended, true, false);
            }
        }
        for QuestionEffects {
            question,
            wake,
            card,
        } in self.store.pending_question_effects().await?
        {
            self.settle_later(question, card, wake);
        }
        Ok(())
    }

    /// Performs the owed effects of an ended question in the background.
    fn settle_later(self: &Arc<Self>, question: Question, card: bool, wake: bool) {
        let first_try = self
            .busy
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(question.id.clone());
        if !first_try {
            return;
        }
        let service = self.clone();
        tokio::spawn(async move {
            service.settle(&question, card, wake).await;
            service
                .busy
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&question.id);
        });
    }

    async fn settle(&self, question: &Question, card: bool, wake: bool) {
        if card {
            match self.rewrite_card(question).await {
                Ok(()) => self.done(question, Effect::Card).await,
                Err(e) => tracing::warn!(question = %question.id, "question card not updated: {e}"),
            }
        }
        if wake {
            match self.wake(question).await {
                Ok(()) => self.done(question, Effect::Wake).await,
                Err(e) => tracing::warn!(question = %question.id, "question wake-up failed: {e}"),
            }
        }
    }

    async fn done(&self, question: &Question, effect: Effect) {
        if let Err(e) = self.store.mark_effect_done(&question.id, effect).await {
            tracing::warn!(question = %question.id, "question effect not marked done: {e}");
        }
    }

    async fn rewrite_card(&self, question: &Question) -> Result<(), DomainError> {
        let session = self.store.get_session(&question.session_id).await?;
        let Some(channel_id) = session.channel_id else {
            return Ok(());
        };
        self.platforms
            .get(&channel_id)?
            .show_question(question)
            .await
    }

    /// Starts the turn that tells the agent how its question ended.
    async fn wake(&self, question: &Question) -> Result<(), DomainError> {
        let session = self.store.get_session(&question.session_id).await?;
        let Some(channel_id) = session.channel_id.as_deref() else {
            return Ok(());
        };
        if session.status == SessionStatus::Closed {
            return Ok(()); // nobody to wake
        }
        let now = self.clock.now_ms();
        let turn = match (&question.status, &question.answer) {
            (QuestionStatus::Answered, Some(answer)) => {
                self.store
                    .post_chat_turn(
                        channel_id,
                        &session.id,
                        ChatMessage {
                            direct: None,
                            message_id: format!("question:{}", question.id),
                            text: answer_text(question, answer),
                            author_id: answer.answered_by_open_id.clone(),
                            author_name: answer.answered_by.clone(),
                            chat_label: None,
                            sent_at: Some(answer.answered_at),
                            attachments: Vec::new(),
                        },
                        now,
                    )
                    .await?
            }
            (QuestionStatus::Expired, _) => {
                self.store
                    .post_system_turn(
                        channel_id,
                        &session.id,
                        &format!("question:{}:expired", question.id),
                        &format!(
                            "Your question \"{}\" timed out without an answer. Decide how to \
                             proceed without it, or ask again if the answer is essential.",
                            question.prompt
                        ),
                        now,
                    )
                    .await?
            }
            _ => None,
        };
        if turn.is_some() {
            self.wake.notify_one();
        }
        Ok(())
    }
}

/// The text the agent's wake-up turn carries for an answer.
fn answer_text(question: &Question, answer: &QuestionAnswer) -> String {
    let mut text = format!("Answer to your question \"{}\":", question.prompt);
    if !answer.selected.is_empty() {
        text.push_str(&format!("\nSelected: {}", answer.selected.join(", ")));
    }
    if let Some(other) = &answer.other {
        text.push_str(&format!("\nOther: {other}"));
    }
    text
}

/// Checks an answer against the question's shape.
fn build_answer(
    question: &Question,
    input: &AnswerInput,
    now: i64,
) -> Result<QuestionAnswer, Rejection> {
    let selection = &input.selection;
    let mut indexes = selection.option_indexes.clone();
    indexes.sort_unstable();
    indexes.dedup();
    if indexes.iter().any(|index| *index >= question.options.len()) {
        return Err(Rejection::BadOption);
    }
    if !question.multi_select && indexes.len() > 1 {
        return Err(Rejection::TooManyChoices);
    }
    let other = selection
        .other
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    if other.is_some() && !question.allow_other {
        return Err(Rejection::OtherNotAllowed);
    }
    if other.is_some_and(|text| text.chars().count() > MAX_OTHER_CHARS) {
        return Err(Rejection::OtherTooLong);
    }
    if indexes.is_empty() && other.is_none() {
        return Err(Rejection::NothingChosen);
    }
    Ok(QuestionAnswer {
        selected: indexes
            .iter()
            .map(|index| question.options[*index].label.clone())
            .collect(),
        other: other.map(str::to_owned),
        answered_by_open_id: input.operator_open_id.clone(),
        answered_by: input.operator_name.clone(),
        answered_at: now,
    })
}

struct Draft {
    prompt: String,
    options: Vec<QuestionOption>,
    multi_select: bool,
    allow_other: bool,
    timeout_minutes: i64,
}

fn validate(args: &AskArgs) -> Result<Draft, DomainError> {
    let invalid = DomainError::Validation;
    let prompt = args.question.trim();
    if prompt.is_empty() || prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err(invalid(format!(
            "question must be 1 to {MAX_PROMPT_CHARS} characters"
        )));
    }
    if !(MIN_OPTIONS..=MAX_OPTIONS).contains(&args.options.len()) {
        return Err(invalid(format!(
            "options must hold {MIN_OPTIONS} to {MAX_OPTIONS} entries"
        )));
    }
    let mut options: Vec<QuestionOption> = Vec::new();
    for option in &args.options {
        let label = option.label.trim();
        if label.is_empty() || label.chars().count() > MAX_LABEL_CHARS {
            return Err(invalid(format!(
                "an option label must be 1 to {MAX_LABEL_CHARS} characters"
            )));
        }
        if options.iter().any(|seen| seen.label == label) {
            return Err(invalid(format!("option labels must be distinct: {label}")));
        }
        let description = option
            .description
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty());
        if description.is_some_and(|text| text.chars().count() > MAX_DESCRIPTION_CHARS) {
            return Err(invalid(format!(
                "an option description is limited to {MAX_DESCRIPTION_CHARS} characters"
            )));
        }
        options.push(QuestionOption {
            label: label.to_owned(),
            description: description.map(str::to_owned),
        });
    }
    let timeout_minutes = args.timeout_minutes.unwrap_or(DEFAULT_TIMEOUT_MINUTES);
    if !(1..=MAX_TIMEOUT_MINUTES).contains(&timeout_minutes) {
        return Err(invalid(format!(
            "timeoutMinutes must be 1 to {MAX_TIMEOUT_MINUTES}"
        )));
    }
    Ok(Draft {
        prompt: prompt.to_owned(),
        options,
        multi_select: args.multi_select,
        allow_other: args.allow_other,
        timeout_minutes,
    })
}

fn ask_result(question: &Question) -> Value {
    json!({
        "questionId": question.id,
        "expiresAt": question.expires_at,
        "note": "The question is posted. End your turn now with at most one sentence; the \
                 answer arrives as the next message.",
    })
}

/// The platform's dedup id of a question's card.
fn card_uuid(key: &str) -> String {
    let digest = Sha256::digest(format!("question-card:{key}").as_bytes());
    let mut hex = String::with_capacity(36);
    for byte in digest.iter().take(18) {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

/// The `ask_user_question` tool over the service.
pub struct AskUserQuestion(pub Arc<QuestionService>);

#[async_trait]
impl ServerTool for AskUserQuestion {
    fn spec(&self) -> ServerToolSpec {
        ServerToolSpec {
            binding: None,
            upload: false,
            name: "ask_user_question".to_owned(),
            description: "Ask the people in this conversation a multiple-choice question when you \
                need a decision you cannot make yourself. The question is posted as a card with \
                one button per option. After calling it, end your turn with at most one \
                sentence: the answer arrives as the next message, or a timeout notice follows. \
                One question can be open at a time; a person writing in the conversation \
                withdraws it."
                .to_owned(),
            parameters: json!({
                "type": "object",
                "required": ["question", "options"],
                "properties": {
                    "question": {"type": "string", "description": "The question, at most 500 characters"},
                    "options": {
                        "type": "array",
                        "description": "2 to 6 distinct choices",
                        "items": {
                            "type": "object",
                            "required": ["label"],
                            "properties": {
                                "label": {"type": "string", "description": "At most 40 characters"},
                                "description": {"type": "string", "description": "At most 100 characters"},
                            },
                        },
                    },
                    "multiSelect": {"type": "boolean", "description": "Allow choosing several options"},
                    "allowOther": {"type": "boolean", "description": "Let people type their own answer"},
                    "timeoutMinutes": {"type": "integer", "description": "Minutes until the question expires; default 1440, at most 10080"},
                },
            }),
            effect: ToolEffect::Write,
            availability: ToolAvailability::SessionOnly,
        }
    }

    async fn call(&self, ctx: &RunContext, args: Value) -> Result<Value, DomainError> {
        self.0.ask(ctx, args).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> AskArgs {
        serde_json::from_value(value).expect("arguments")
    }

    fn two_options() -> Value {
        json!([{"label": "a"}, {"label": "b", "description": "second"}])
    }

    fn rejected(value: Value) -> String {
        match validate(&args(value)) {
            Err(DomainError::Validation(reason)) => reason,
            Err(other) => panic!("wrong error: {other}"),
            Ok(_) => panic!("accepted"),
        }
    }

    #[test]
    fn a_question_is_trimmed_and_given_the_default_timeout() {
        let draft = validate(&args(
            json!({"question": "  Which?  ", "options": two_options()}),
        ))
        .expect("valid");
        assert_eq!(draft.prompt, "Which?");
        assert_eq!(draft.timeout_minutes, DEFAULT_TIMEOUT_MINUTES);
        assert_eq!(draft.options[1].description.as_deref(), Some("second"));
        assert!(!draft.multi_select && !draft.allow_other);
    }

    #[test]
    fn the_shape_of_a_question_is_bounded() {
        let long = "x".repeat(MAX_PROMPT_CHARS + 1);
        assert!(rejected(json!({"question": long, "options": two_options()})).contains("question"));
        assert!(
            rejected(json!({"question": "q", "options": [{"label": "a"}]})).contains("options")
        );
        let seven: Vec<Value> = (0..7).map(|i| json!({"label": i.to_string()})).collect();
        assert!(rejected(json!({"question": "q", "options": seven})).contains("options"));
        assert!(
            rejected(json!({"question": "q", "options": [{"label": "a"}, {"label": " a "}]}))
                .contains("distinct")
        );
        assert!(
            rejected(json!({"question": "q", "options": two_options(), "timeoutMinutes": 0}))
                .contains("timeoutMinutes")
        );
        assert!(
            rejected(json!({
                "question": "q", "options": two_options(),
                "timeoutMinutes": MAX_TIMEOUT_MINUTES + 1,
            }))
            .contains("timeoutMinutes")
        );
    }

    fn question(multi_select: bool, allow_other: bool) -> Question {
        let draft = validate(&args(json!({
            "question": "q", "options": two_options(),
            "multiSelect": multi_select, "allowOther": allow_other,
        })))
        .expect("valid");
        Question {
            id: "q1".to_owned(),
            session_id: "s1".to_owned(),
            run_id: "r1".to_owned(),
            idempotency_key: "r1:c1".to_owned(),
            prompt: draft.prompt,
            options: draft.options,
            multi_select,
            allow_other,
            status: QuestionStatus::Open,
            created_at: 0,
            expires_at: 1,
            resolved_at: None,
            answer: None,
            card_id: String::new(),
            card_message_id: String::new(),
        }
    }

    fn pick(indexes: &[usize], other: Option<&str>) -> AnswerInput {
        AnswerInput {
            question_id: "q1".to_owned(),
            operator_open_id: "ou_a".to_owned(),
            operator_name: "Ann".to_owned(),
            selection: Selection {
                option_indexes: indexes.to_vec(),
                other: other.map(str::to_owned),
            },
        }
    }

    #[test]
    fn an_answer_names_the_chosen_labels_and_who_chose() {
        let answer = build_answer(&question(true, true), &pick(&[1, 0, 1], Some(" more ")), 7)
            .expect("valid");
        assert_eq!(answer.selected, ["a", "b"]);
        assert_eq!(answer.other.as_deref(), Some("more"));
        assert_eq!(
            (answer.answered_by.as_str(), answer.answered_at),
            ("Ann", 7)
        );
    }

    #[test]
    fn an_answer_that_does_not_fit_the_question_is_rejected() {
        let single = question(false, false);
        let cases = [
            (pick(&[], None), Rejection::NothingChosen),
            (pick(&[], Some("  ")), Rejection::NothingChosen),
            (pick(&[5], None), Rejection::BadOption),
            (pick(&[0, 1], None), Rejection::TooManyChoices),
            (pick(&[0], Some("x")), Rejection::OtherNotAllowed),
        ];
        for (input, expected) in cases {
            assert_eq!(build_answer(&single, &input, 0), Err(expected));
        }
        let long = "x".repeat(MAX_OTHER_CHARS + 1);
        assert_eq!(
            build_answer(&question(false, true), &pick(&[], Some(&long)), 0),
            Err(Rejection::OtherTooLong)
        );
    }

    #[test]
    fn the_wake_up_text_carries_the_answer() {
        let answer = build_answer(&question(true, true), &pick(&[0], Some("or c")), 7).unwrap();
        let text = answer_text(&question(true, true), &answer);
        assert!(
            text.contains("Selected: a") && text.contains("Other: or c"),
            "{text}"
        );
    }
}
