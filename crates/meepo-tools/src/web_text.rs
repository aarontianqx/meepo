//! Extract bounded text without building a DOM or walking attacker-controlled ancestor chains.
use html5ever::tokenizer::{
    BufferQueue, StartTag, Token, TokenSink, TokenSinkResult, Tokenizer, states::RawKind,
};
use std::cell::RefCell;

#[derive(Default)]
struct Page {
    title: String,
    main: String,
    article: String,
    body: String,
    in_title: bool,
    in_main: bool,
    in_article: bool,
    hidden: usize,
}
#[derive(Default)]
struct Reader(RefCell<Page>);

fn append(out: &mut String, text: &str) {
    if out.len() >= 50000 {
        return;
    }
    let end = text.floor_char_boundary((50000 - out.len()).min(text.len()));
    out.push_str(&text[..end]);
}

impl TokenSink for Reader {
    type Handle = ();
    fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
        let mut page = self.0.borrow_mut();
        match token {
            Token::TagToken(tag) => {
                let start = tag.kind == StartTag;
                let name = tag.name.as_ref();
                match name {
                    "script" | "style" | "nav" | "template" | "svg" | "footer" | "noscript" => {
                        if start {
                            page.hidden += 1;
                            if name == "script" {
                                return TokenSinkResult::RawData(RawKind::ScriptData);
                            }
                            if name == "style" {
                                return TokenSinkResult::RawData(RawKind::Rawtext);
                            }
                        } else {
                            page.hidden = page.hidden.saturating_sub(1)
                        }
                    }
                    "title" if page.hidden == 0 => page.in_title = start,
                    "article" if page.hidden == 0 => page.in_article = start,
                    "main" if page.hidden == 0 => page.in_main = start,
                    _ => {}
                }
                append(&mut page.body, " ");
                if page.in_article {
                    append(&mut page.article, " ")
                }
                if page.in_main {
                    append(&mut page.main, " ")
                }
            }
            Token::CharacterTokens(s) if page.hidden == 0 => {
                if page.in_title {
                    append(&mut page.title, &s)
                } else {
                    append(&mut page.body, &s);
                    if page.in_article {
                        append(&mut page.article, &s)
                    }
                    if page.in_main {
                        append(&mut page.main, &s)
                    }
                }
            }
            _ => {}
        }
        TokenSinkResult::Continue
    }
}
pub fn extract(html: &str) -> (Option<String>, String, bool) {
    let input = BufferQueue::default();
    input.push_back(html.into());
    let tokenizer = Tokenizer::new(Reader::default(), Default::default());
    let _ = tokenizer.feed(&input);
    tokenizer.end();
    let page = tokenizer.sink.0.into_inner();
    let title = page.title.trim();
    let content = [page.article, page.main, page.body]
        .into_iter()
        .find(|s| !s.trim().is_empty())
        .unwrap_or_default();
    let text = content.split_whitespace().collect::<Vec<_>>().join(" ");
    (
        (!title.is_empty()).then(|| title.to_owned()),
        text,
        content.len() >= 50000,
    )
}
