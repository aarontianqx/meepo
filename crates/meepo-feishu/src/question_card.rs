//! The card of an agent's question: how it renders open and settled, and how a button or form
//! callback reads back into a selection.

use crate::components::{Button, actions};
use meepo_core::{Question, QuestionStatus};
use meepo_server_domain::{MAX_OTHER_CHARS, Selection};
use serde_json::{Value, json};

/// The `action` of the callback value that answers a question.
pub const ANSWER_ACTION: &str = "answer_question";

/// The card of an open question: one button per option, or a form when several options may be
/// chosen or the answer may be free text.
pub fn open_card(question: &Question) -> String {
    let mut elements = vec![json!({
        "tag": "markdown",
        "content": format!("**❓ {}**", question.prompt),
    })];
    if question
        .options
        .iter()
        .any(|option| option.description.is_some())
    {
        let lines: Vec<String> = question
            .options
            .iter()
            .map(|option| match &option.description {
                Some(description) => format!("- **{}**: {description}", option.label),
                None => format!("- **{}**", option.label),
            })
            .collect();
        elements.push(json!({ "tag": "markdown", "content": lines.join("\n") }));
    }
    if question.multi_select || question.allow_other {
        elements.push(form(question));
    } else {
        let choices = question.options.iter().enumerate().map(|(index, option)| {
            Button::Default.callback(
                &option.label,
                json!({
                    "action": ANSWER_ACTION, "questionId": question.id, "option": index,
                }),
            )
        });
        // Keep longer alternatives on their own lines at the full available width.
        if question
            .options
            .iter()
            .all(|o| o.label.chars().count() <= 8)
        {
            elements.push(actions(choices));
        } else {
            elements.extend(choices);
        }
    }
    card(elements)
}

fn form(question: &Question) -> Value {
    let options: Vec<Value> = question
        .options
        .iter()
        .enumerate()
        .map(|(index, option)| {
            json!({
                "text": { "tag": "plain_text", "content": option.label },
                "value": index.to_string(),
            })
        })
        .collect();
    let mut elements = vec![json!({
        "tag": if question.multi_select { "multi_select_static" } else { "select_static" },
        "name": "choice",
        "placeholder": { "tag": "plain_text", "content": "请选择" },
        "options": options,
    })];
    if question.allow_other {
        elements.push(json!({
            "tag": "input",
            "name": "other",
            "placeholder": { "tag": "plain_text", "content": "或者输入其他答案" },
            "max_length": MAX_OTHER_CHARS,
        }));
    }
    let mut submit = Button::Primary.callback(
        "提交",
        json!({
            "action": ANSWER_ACTION, "questionId": question.id,
        }),
    );
    submit["name"] = json!("submit");
    submit["form_action_type"] = json!("submit");
    elements.push(submit);
    json!({ "tag": "form", "name": "answer_form", "elements": elements })
}

/// The card of a question that ended: the question and how it ended, without controls.
pub fn settled_card(question: &Question) -> String {
    let outcome = match question.status {
        QuestionStatus::Answered => match &question.answer {
            Some(answer) => {
                let mut parts = Vec::new();
                if !answer.selected.is_empty() {
                    parts.push(answer.selected.join("、"));
                }
                if let Some(other) = &answer.other {
                    parts.push(format!("其他：{other}"));
                }
                format!("✅ {} 已回答：{}", answer.answered_by, parts.join("；"))
            }
            None => "✅ 已回答".to_owned(),
        },
        QuestionStatus::Expired => "⌛ 已过期，未收到回答".to_owned(),
        QuestionStatus::Superseded => "已被新的消息取代".to_owned(),
        QuestionStatus::Cancelled => "会话已结束，问题已取消".to_owned(),
        QuestionStatus::Open => "等待回答".to_owned(),
    };
    card(vec![
        json!({ "tag": "markdown", "content": format!("**❓ {}**", question.prompt) }),
        json!({ "tag": "markdown", "content": outcome }),
    ])
}

fn card(elements: Vec<Value>) -> String {
    json!({
        "schema": "2.0",
        "config": { "update_multi": true },
        "body": { "elements": elements },
    })
    .to_string()
}

/// Reads a callback of the question card: the question and what was chosen (wire input).
pub fn selection_of_callback(
    value: &Value,
    form_value: Option<&Value>,
) -> Option<(String, Selection)> {
    if value.get("action").and_then(Value::as_str) != Some(ANSWER_ACTION) {
        return None;
    }
    let question_id = value.get("questionId").and_then(Value::as_str)?.to_owned();
    let mut option_indexes: Vec<usize> = value
        .get("option")
        .and_then(Value::as_u64)
        .and_then(|index| usize::try_from(index).ok())
        .into_iter()
        .collect();
    let mut other = None;
    if let Some(form) = form_value {
        let choice = form.get("choice");
        let chosen: Vec<&str> = match choice {
            Some(Value::String(one)) => vec![one.as_str()],
            Some(Value::Array(many)) => many.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        option_indexes.extend(chosen.iter().filter_map(|text| text.parse::<usize>().ok()));
        other = form.get("other").and_then(Value::as_str).map(str::to_owned);
    }
    Some((
        question_id,
        Selection {
            option_indexes,
            other,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use meepo_core::{QuestionAnswer, QuestionOption};

    fn question(multi_select: bool, allow_other: bool) -> Question {
        Question {
            id: "q_1".into(),
            session_id: "s".into(),
            run_id: "r".into(),
            idempotency_key: "k".into(),
            prompt: "Deploy now?".into(),
            options: vec![
                QuestionOption {
                    label: "Yes".into(),
                    description: Some("ship it".into()),
                },
                QuestionOption {
                    label: "No".into(),
                    description: None,
                },
            ],
            multi_select,
            allow_other,
            status: QuestionStatus::Open,
            created_at: 0,
            expires_at: 0,
            resolved_at: None,
            answer: None,
            card_id: String::new(),
            card_message_id: String::new(),
        }
    }

    fn elements(card: &str) -> Vec<Value> {
        let card: Value = serde_json::from_str(card).expect("json");
        card["body"]["elements"]
            .as_array()
            .expect("elements")
            .clone()
    }

    #[test]
    fn a_plain_question_shows_one_callback_button_per_option() {
        let elements = elements(&open_card(&question(false, false)));
        let row = elements.last().expect("choices");
        assert_eq!(row["flex_mode"], "flow");
        let buttons: Vec<_> = row["columns"]
            .as_array()
            .expect("columns")
            .iter()
            .map(|c| &c["elements"][0])
            .collect();
        assert!(buttons.iter().all(|b| b["size"] == "small"));
        assert_eq!(buttons.len(), 2);
        assert_eq!(buttons[1]["behaviors"][0]["value"]["option"], 1);
        assert_eq!(buttons[1]["behaviors"][0]["value"]["questionId"], "q_1");
    }

    #[test]
    fn long_options_get_separate_rows() {
        let mut q = question(false, false);
        q.options[1].label = "Keep the existing configuration".into();
        let items = elements(&open_card(&q));
        assert_eq!(items.iter().filter(|e| e["tag"] == "button").count(), 2);
        assert_eq!(
            items.last().expect("choice")["text"]["content"],
            q.options[1].label
        );
    }

    #[test]
    fn several_choices_or_free_text_use_a_form() {
        let multi = elements(&open_card(&question(true, true)));
        let form = multi.iter().find(|e| e["tag"] == "form").expect("form");
        let tags: Vec<&str> = form["elements"]
            .as_array()
            .expect("elements")
            .iter()
            .filter_map(|e| e["tag"].as_str())
            .collect();
        assert_eq!(tags, ["multi_select_static", "input", "button"]);
        let single_other = elements(&open_card(&question(false, true)));
        assert_eq!(
            single_other
                .iter()
                .find(|e| e["tag"] == "form")
                .expect("form")["elements"][0]["tag"],
            "select_static"
        );
    }

    #[test]
    fn a_settled_card_has_no_controls_and_names_the_answerer() {
        let mut answered = question(false, true);
        answered.status = QuestionStatus::Answered;
        answered.answer = Some(QuestionAnswer {
            selected: vec!["Yes".into()],
            other: Some("tomorrow".into()),
            answered_by_open_id: "ou_a".into(),
            answered_by: "Ann".into(),
            answered_at: 0,
        });
        let card = settled_card(&answered);
        assert!(!card.contains("button") && !card.contains("form"));
        assert!(card.contains("Ann 已回答：Yes；其他：tomorrow"));
        let mut expired = question(false, false);
        expired.status = QuestionStatus::Expired;
        assert!(settled_card(&expired).contains("已过期"));
    }

    #[test]
    fn callbacks_read_back_as_selections() {
        let button = json!({ "action": ANSWER_ACTION, "questionId": "q_1", "option": 1 });
        let (id, selection) = selection_of_callback(&button, None).expect("selection");
        assert_eq!(id, "q_1");
        assert_eq!(selection.option_indexes, vec![1]);

        let submit = json!({ "action": ANSWER_ACTION, "questionId": "q_1" });
        let form = json!({ "choice": ["0", "1"], "other": "maybe" });
        let (_, selection) = selection_of_callback(&submit, Some(&form)).expect("selection");
        assert_eq!(selection.option_indexes, vec![0, 1]);
        assert_eq!(selection.other.as_deref(), Some("maybe"));

        let single = json!({ "choice": "1" });
        let (_, selection) = selection_of_callback(&submit, Some(&single)).expect("selection");
        assert_eq!(selection.option_indexes, vec![1]);

        assert!(selection_of_callback(&json!({ "action": "abort_run" }), None).is_none());
    }
}
