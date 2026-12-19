//! Summarizes the old part of a transcript while a context is rebuilt: in chunks small enough for
//! the model, each continuing the summary of the last, and as a plain excerpt when that fails.

use meepo_agent::{Effort, ModelClient, SummaryError, Usage, summarize_chunk};
use tokio_util::sync::CancellationToken;

/// The most bytes of conversation text one summary request reads.
const CHUNK_BYTES: usize = 32_000;

/// The most bytes a summary keeps, and so what each chunk's summary is cut to before the next
/// chunk builds on it.
const SUMMARY_BYTES: usize = 16_000;

/// What an excerpt keeps of the text it stands in for.
const EXCERPT_BYTES: usize = 8_000;

const EXCERPT_WARNING: &str = "[上下文已截断：历史摘要生成失败；原始事件保留于 Console。以下仅为不完整摘录，不应假定遗漏部分的事实。]";

const INHERITED_WARNING: &str = "[上下文已截断：本摘要继承了此前失败摘要的不完整摘录；原始事件保留于 Console，下次冷恢复将重试。]";

/// What the summary of a transcript prefix is made with.
pub struct Summarizer<'a> {
    pub channel: Option<(&'a crate::run_channel::RunChannel, std::time::Instant)>,
    pub model: &'a dyn ModelClient,
    pub effort: Option<Effort>,
    /// Tokens: a chunk is at most a quarter of it, in bytes.
    pub context_window: u32,
    pub cancel: &'a CancellationToken,
}

/// A transcript prefix's summary and whether it is only an excerpt.
pub struct Summary {
    pub text: String,
    pub degraded: bool,
    /// What the requests made for it cost, failed ones included.
    pub spent: Usage,
}

/// How summarizing stopped without a summary or an excerpt.
#[derive(Debug, PartialEq, Eq)]
pub struct Cancelled;

impl Summarizer<'_> {
    /// Summarizes `conversation`, continuing `previous`. `inherited` says the earlier summary was
    /// an excerpt, so this one cannot be better than that.
    pub async fn summarize(
        &self,
        previous: Option<&str>,
        inherited: bool,
        conversation: &str,
    ) -> Result<Summary, Cancelled> {
        let budget = CHUNK_BYTES.min(self.context_window as usize / 4);
        let mut spent = Usage::default();
        match self
            .in_chunks(previous, conversation, budget, &mut spent)
            .await
        {
            Ok(text) if inherited => Ok(Summary {
                text: format!("{INHERITED_WARNING}\n{text}"),
                degraded: true,
                spent,
            }),
            Ok(text) => Ok(Summary {
                text,
                degraded: false,
                spent,
            }),
            Err(SummaryError::Cancelled) => Err(Cancelled),
            Err(SummaryError::Failed) => {
                let whole = format!("{}{conversation}", previous.unwrap_or_default());
                Ok(Summary {
                    text: format!("{EXCERPT_WARNING}\n{}", keep_ends(&whole, EXCERPT_BYTES)),
                    degraded: true,
                    spent,
                })
            }
        }
    }

    async fn in_chunks(
        &self,
        previous: Option<&str>,
        conversation: &str,
        budget: usize,
        spent: &mut Usage,
    ) -> Result<String, SummaryError> {
        if budget < 1024 {
            return Err(SummaryError::Failed);
        }
        let mut summary = previous.map(str::to_owned);
        let mut rest = conversation;
        while !rest.is_empty() {
            let (chunk, after) = split_at_boundary(rest, budget);
            rest = after;
            let (made, usage) = summarize_chunk(
                self.model,
                self.effort,
                summary.as_deref(),
                chunk,
                u64::from(self.context_window),
                self.cancel,
            )
            .await;
            *spent += usage;
            if let Some((channel, start)) = self.channel {
                use meepo_protocol::events::{Activity, CanonicalEvent};
                let mut event = crate::sink::metric(
                    Activity::Rebuild,
                    usage,
                    start.elapsed().as_millis() as u64,
                );
                if let CanonicalEvent::RunMetric { measurement, .. } = &mut event {
                    measurement.degraded = made.is_err();
                }
                if channel.append(vec![event]).await.is_err() {
                    self.cancel.cancel();
                    return Err(SummaryError::Cancelled);
                }
            }
            summary = Some(keep_ends(&made?, budget.min(SUMMARY_BYTES)));
        }
        summary.ok_or(SummaryError::Failed)
    }
}

/// `text` cut after at most `limit` bytes, on a character boundary.
fn split_at_boundary(text: &str, limit: usize) -> (&str, &str) {
    let mut end = limit.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.split_at(end)
}

/// `text` as is when it fits `limit` bytes; else its beginning and end around a marker.
fn keep_ends(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let marker = format!("\n[内容已截断 / truncated; originalBytes={}]\n", text.len());
    let half = limit.saturating_sub(marker.len() + 16) / 2;
    let (head, _) = split_at_boundary(text, half);
    let mut start = text.len() - half;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("{head}{marker}{}", &text[start..])
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use meepo_agent::{Message, ModelError, ModelEvent, ModelRequest, Part, Stop, Usage};
    use tokio::sync::mpsc;

    use super::*;

    /// Answers each request with the next scripted reply (`None` is a failure) and keeps what it
    /// was asked.
    struct Scripted {
        replies: Mutex<VecDeque<Option<&'static str>>>,
        asked: Mutex<Vec<String>>,
    }

    impl Scripted {
        fn new(replies: Vec<Option<&'static str>>) -> Scripted {
            Scripted {
                replies: Mutex::new(replies.into()),
                asked: Mutex::new(vec![]),
            }
        }
    }

    impl ModelClient for Scripted {
        fn stream(&self, request: ModelRequest) -> mpsc::Receiver<ModelEvent> {
            let Message::User { parts } = &request.messages[0] else {
                panic!("a summary request is one user message");
            };
            let Part::Text { text } = &parts[0] else {
                panic!("text")
            };
            self.asked.lock().unwrap().push(text.clone());
            let (events, receiver) = mpsc::channel(2);
            let event = match self.replies.lock().unwrap().pop_front().flatten() {
                Some(reply) => ModelEvent::Done {
                    message: Message::Assistant {
                        parts: vec![Part::Text {
                            text: reply.to_owned(),
                        }],
                        origin: "test".to_owned(),
                    },
                    usage: Usage {
                        input: 10,
                        output: 2,
                        ..Usage::default()
                    },
                    stop: Stop::End,
                },
                None => ModelEvent::Failed(ModelError::Fatal("refused".to_owned())),
            };
            events.try_send(event).unwrap();
            receiver
        }
    }

    async fn summarize(
        model: &Scripted,
        context_window: u32,
        previous: Option<&str>,
        inherited: bool,
        conversation: &str,
    ) -> Summary {
        let cancel = CancellationToken::new();
        let summarizer = Summarizer {
            channel: None,
            model,
            effort: None,
            context_window,
            cancel: &cancel,
        };
        summarizer
            .summarize(previous, inherited, conversation)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn each_chunk_continues_the_summary_of_the_one_before() {
        let model = Scripted::new(vec![Some("S1"), Some("S2")]);
        // A window of 8192 tokens reads 2048 bytes at a time.
        let conversation = format!("{}{}", "a".repeat(2048), "b".repeat(100));
        let made = summarize(&model, 8192, None, false, &conversation).await;
        assert_eq!((made.text.as_str(), made.degraded), ("S2", false));
        assert_eq!(
            (made.spent.input, made.spent.output),
            (20, 4),
            "both requests are counted"
        );
        let asked = model.asked.lock().unwrap();
        assert_eq!(asked.len(), 2);
        assert!(!asked[0].contains("<previous-summary>"));
        assert!(
            asked[1].contains("<previous-summary>\nS1\n"),
            "{}",
            asked[1]
        );
        assert!(asked[1].contains(&"b".repeat(100)) && !asked[1].contains("aaaa"));
    }

    #[tokio::test]
    async fn a_summary_that_cannot_be_made_is_an_excerpt_marked_degraded() {
        let model = Scripted::new(vec![None]);
        let made = summarize(&model, 8192, Some("EARLIER"), false, "recent talk").await;
        assert!(made.degraded);
        assert!(made.text.starts_with(EXCERPT_WARNING), "{}", made.text);
        assert!(made.text.contains("EARLIERrecent talk"), "{}", made.text);
    }

    #[tokio::test]
    async fn what_builds_on_an_excerpt_stays_one() {
        let model = Scripted::new(vec![Some("S")]);
        let made = summarize(&model, 8192, Some("excerpt"), true, "more").await;
        assert!(made.degraded);
        assert!(made.text.starts_with(INHERITED_WARNING));
        assert!(made.text.ends_with("\nS"));
    }

    #[tokio::test]
    async fn a_window_too_small_for_a_useful_chunk_gives_an_excerpt() {
        let model = Scripted::new(vec![]);
        let made = summarize(&model, 2048, None, false, "talk").await;
        assert!(made.degraded);
        assert!(model.asked.lock().unwrap().is_empty());
    }

    /// Never answers.
    struct Hangs;

    impl ModelClient for Hangs {
        fn stream(&self, _request: ModelRequest) -> mpsc::Receiver<ModelEvent> {
            let (events, receiver) = mpsc::channel(1);
            std::mem::forget(events); // an open stream that stays silent
            receiver
        }
    }

    #[tokio::test]
    async fn cancelling_stops_the_summary() {
        let cancel = CancellationToken::new();
        let summarizer = Summarizer {
            channel: None,
            model: &Hangs,
            effort: None,
            context_window: 8192,
            cancel: &cancel,
        };
        cancel.cancel();
        let outcome = summarizer.summarize(None, false, "talk").await;
        assert!(matches!(outcome, Err(Cancelled)));
    }
}
