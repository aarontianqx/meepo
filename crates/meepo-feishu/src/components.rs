//! Shared presentation for the channel's own CardKit controls.
use serde_json::{Value, json};

pub enum Button {
    Default,
    Primary,
    Stop,
}

impl Button {
    pub fn render(&self, label: &str, behavior: Value) -> Value {
        let (kind, size) = match self {
            Self::Default => ("default", "small"),
            Self::Primary => ("primary", "small"),
            Self::Stop => ("danger", "tiny"),
        };
        json!({
            "tag": "button", "type": kind, "size": size,
            "text": {"tag": "plain_text", "content": label},
            "behaviors": [behavior]
        })
    }

    pub fn callback(&self, label: &str, value: Value) -> Value {
        self.render(label, json!({"type": "callback", "value": value}))
    }
}

pub fn caption(content: &str) -> Value {
    json!({
        "tag": "div",
        "text": {"tag": "plain_text", "content": content, "text_size": "notation", "text_color": "grey"}
    })
}

pub fn actions(buttons: impl IntoIterator<Item = Value>) -> Value {
    let columns: Vec<_> = buttons
        .into_iter()
        .map(|button| json!({"tag":"column", "width":"auto", "elements":[button]}))
        .collect();
    json!({"tag":"column_set", "flex_mode":"flow", "horizontal_spacing":"8px", "columns":columns})
}

pub fn status_row(status: &str, run_id: &str) -> Value {
    let mut stop = Button::Stop.callback("停止", json!({"action":"abort_run", "runId":run_id}));
    stop["name"] = json!("abort_run");
    // Reserve the action's intrinsic width even when the status wraps on mobile.
    json!({
        "tag":"column_set", "flex_mode":"none", "horizontal_spacing":"8px",
        "columns":[
            {"tag":"column", "width":"weighted", "weight":1, "vertical_align":"center",
             "elements":[caption(status)]},
            {"tag":"column", "width":"auto", "vertical_align":"center", "elements":[stop]}
        ]
    })
}
