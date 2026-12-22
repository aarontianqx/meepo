//! A bounded tokenizer, with source offsets for a requested fragment. Never fetch subresources.
use html5ever::tokenizer::{
    BufferQueue, StartTag, Tag, Token, TokenSink, TokenSinkResult, Tokenizer, states::RawKind,
};
use reqwest::Url;
use std::{cell::RefCell, ops::Range};
use tokio_util::sync::CancellationToken;

const MAX_TEXT: usize = 4 * 1024 * 1024;
const MAX_LINKS: usize = 16_384;
const MAX_DEPTH: usize = 128;
const MAX_TAGS: usize = 250_000;

#[derive(Default)]
pub(crate) struct Document {
    pub title: Option<String>,
    pub text: String,
    pub anchor: Option<usize>,
    pub author: Option<String>,
    pub published: Option<String>,
    pub limited: bool,
}

struct Frame {
    name: String,
    start: usize,
    hidden: bool,
    link: Option<String>,
}
#[derive(Default)]
struct Page {
    doc: Document,
    stack: Vec<Frame>,
    main: Option<Range<usize>>,
    article: Option<Range<usize>>,
    title: String,
    space: bool,
    links: usize,
    tags: usize,
    headers: usize,
    cells: usize,
    stopped: bool,
}

fn attr<'a>(tag: &'a Tag, key: &str) -> Option<&'a str> {
    tag.attrs
        .iter()
        .find(|a| a.name.local.as_ref() == key)
        .map(|a| a.value.trim())
}
fn link(base: &Url, target: &str) -> Option<String> {
    if target.is_empty() || target.len() > 4096 {
        return None;
    }
    let url = base.join(target).ok()?;
    if target.starts_with('#') {
        return url.fragment().map(|id| format!("#{id}"));
    }
    (matches!(url.scheme(), "https" | "http")
        && url.username().is_empty()
        && url.password().is_none()
        && url.as_str().len() <= 4096)
        .then(|| url.as_str().replace('(', "%28").replace(')', "%29"))
}

fn block(name: &str) -> bool {
    matches!(
        name,
        "div"
            | "article"
            | "main"
            | "p"
            | "hr"
            | "br"
            | "section"
            | "header"
            | "details"
            | "summary"
            | "li"
            | "ul"
            | "ol"
            | "dl"
            | "dt"
            | "dd"
            | "tr"
            | "table"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "blockquote"
            | "figure"
            | "figcaption"
            | "address"
            | "pre"
    )
}

impl Page {
    fn hidden(&self) -> bool {
        self.stack.last().is_some_and(|f| f.hidden)
    }
    fn inside(&self, name: &str) -> bool {
        self.stack.iter().rev().any(|f| f.name == name)
    }
    fn emit(&mut self, s: &str) {
        let left = MAX_TEXT - self.doc.text.len();
        if s.len() > left {
            self.doc.limited = true;
            self.stopped = true;
        }
        self.doc
            .text
            .push_str(&s[..s.floor_char_boundary(left.min(s.len()))]);
    }
    fn line(&mut self) {
        self.space = false;
        if !self.doc.text.is_empty() && !self.doc.text.ends_with('\n') {
            self.emit("\n")
        }
    }
    fn flush_space(&mut self) {
        if self.space && !self.doc.text.ends_with([' ', '\n']) && !self.doc.text.is_empty() {
            self.emit(" ")
        }
        self.space = false;
    }
    fn text(&mut self, s: &str) {
        if self.hidden() {
            return;
        }
        if self.inside("title") {
            let len = (1024 - self.title.len()).min(s.len());
            self.title.push_str(&s[..s.floor_char_boundary(len)]);
            return;
        }
        if self.inside("pre") {
            self.emit(s);
            return;
        }
        self.space |= s.starts_with(char::is_whitespace);
        for word in s.split_whitespace() {
            self.flush_space();
            self.emit(word);
            self.space = true;
        }
        if !s.trim().is_empty() {
            self.space = s.ends_with(char::is_whitespace)
        }
    }
    fn open(&mut self, tag: &Tag, base: &Url, anchor: Option<&str>) {
        let n = tag.name.as_ref();
        let void = matches!(
            n,
            "area"
                | "base"
                | "br"
                | "col"
                | "embed"
                | "hr"
                | "img"
                | "input"
                | "link"
                | "meta"
                | "param"
                | "source"
                | "track"
                | "wbr"
        );
        let hidden = self.hidden()
            || matches!(
                n,
                "script"
                    | "style"
                    | "nav"
                    | "svg"
                    | "template"
                    | "noscript"
                    | "footer"
                    | "aside"
                    | "iframe"
                    | "canvas"
                    | "form"
                    | "button"
            )
            || attr(tag, "hidden").is_some()
            || attr(tag, "aria-hidden") == Some("true")
            || matches!(
                attr(tag, "role"),
                Some(
                    "navigation"
                        | "banner"
                        | "complementary"
                        | "advertisement"
                        | "contentinfo"
                        | "dialog"
                )
            );
        if self.stack.len() >= MAX_DEPTH {
            self.stopped = true;
            self.doc.limited = true;
            return;
        }
        let mut frame = Frame {
            name: n.to_owned(),
            start: self.doc.text.len(),
            hidden,
            link: None,
        };
        if !hidden {
            let pre = self.inside("pre");
            if block(n) && !pre {
                self.line()
            }
            if self.doc.anchor.is_none()
                && anchor.is_some_and(|id| {
                    attr(tag, "id") == Some(id) || (n == "a" && attr(tag, "name") == Some(id))
                })
            {
                self.doc.anchor = Some(self.doc.text.len());
            }
            if n == "meta" {
                let key = attr(tag, "name").or_else(|| attr(tag, "property"));
                if let Some(v) = attr(tag, "content").filter(|v| !v.is_empty() && v.len() <= 256) {
                    match key {
                        Some("author") => self.doc.author = Some(v.to_owned()),
                        Some("article:published_time" | "datePublished") => {
                            self.doc.published = Some(v.to_owned())
                        }
                        _ => {}
                    }
                }
            } else if pre {
                if n == "code"
                    && self.doc.text.ends_with("~~~\n")
                    && let Some(lang) = attr(tag, "class")
                        .and_then(|v| {
                            v.split_whitespace()
                                .find_map(|c| c.strip_prefix("language-"))
                        })
                        .filter(|s| {
                            s.len() <= 32
                                && s.chars()
                                    .all(|c| c.is_ascii_alphanumeric() || "+-_".contains(c))
                        })
                {
                    self.doc.text.pop();
                    self.emit(lang);
                    self.emit("\n")
                } else if n == "br" {
                    self.emit("\n")
                }
            } else {
                match n {
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => self.emit(&format!(
                        "{} ",
                        "#".repeat(usize::from(n.as_bytes()[1] - b'0'))
                    )),
                    "pre" => self.emit("~~~\n"),
                    "li" => {
                        let depth = self
                            .stack
                            .iter()
                            .filter(|f| matches!(f.name.as_str(), "ol" | "ul"))
                            .count();
                        self.emit(&"  ".repeat(depth.saturating_sub(1)));
                        self.emit(if self.stack.last().is_some_and(|f| f.name == "ol") {
                            "1. "
                        } else {
                            "- "
                        });
                    }
                    "blockquote" => self.emit("> "),
                    "math" => {
                        if let Some(formula) =
                            attr(tag, "alttext").filter(|s| !s.is_empty() && s.len() <= 4096)
                        {
                            self.flush_space();
                            self.emit(formula);
                            frame.hidden = true;
                        }
                    }
                    "code" => {
                        self.flush_space();
                        self.emit("`")
                    }
                    "tr" => {
                        self.cells = 0;
                        self.headers = 0;
                        self.emit("| ")
                    }
                    "td" | "th" => {
                        if self.cells > 0 {
                            self.emit(" | ")
                        }
                        self.cells += 1;
                        self.headers += usize::from(n == "th");
                    }
                    "a" | "img" => {
                        let target = attr(tag, if n == "img" { "src" } else { "href" });
                        // Keep local references compact, especially in generated tables of contents.
                        let self_reference = n == "a"
                            && target.is_some_and(|h| h.starts_with('#'))
                            && attr(tag, "class").is_some_and(|c| {
                                c.contains("selfRef")
                                    || c.contains("headerlink")
                                    || c.contains("heading-anchor")
                            });
                        if n == "img" && attr(tag, "alt").is_none_or(str::is_empty) {
                            return;
                        }
                        if !self_reference && self.links >= MAX_LINKS && target.is_some() {
                            self.doc.limited = true;
                        }
                        if !self_reference
                            && self.links < MAX_LINKS
                            && let Some(href) = target.and_then(|t| link(base, t))
                        {
                            self.links += 1;
                            self.flush_space();
                            if n == "img" {
                                self.emit("![");
                                self.emit(attr(tag, "alt").unwrap_or_default());
                                self.emit(&format!("]({href})"));
                            } else {
                                frame.link = Some(href);
                                self.emit("[");
                            }
                        } else if n == "img" {
                            self.text(attr(tag, "alt").unwrap_or_default())
                        }
                    }
                    _ => {}
                }
            }
        }
        if !void && !tag.self_closing {
            self.stack.push(frame)
        }
    }
    fn close(&mut self, name: &str) {
        let Some(idx) = self.stack.iter().rposition(|f| f.name == name) else {
            return;
        };
        while self.stack.len() > idx {
            let Some(frame) = self.stack.pop() else { break };
            if frame.hidden {
                continue;
            }
            let n = frame.name.as_str();
            if self.inside("pre") {
                continue;
            }
            match n {
                "pre" => {
                    self.line();
                    self.emit("~~~")
                }
                "code" => self.emit("`"),
                "tr" => {
                    self.emit(" |");
                    if self.headers > 0 && self.headers == self.cells {
                        self.line();
                        for _ in 0..self.headers.min(256) {
                            self.emit("| --- ")
                        }
                        self.emit("|")
                    }
                    self.headers = 0;
                }
                "a" => {
                    if let Some(href) = frame.link {
                        if self.doc.text.len() == frame.start + 1
                            && self.doc.text.ends_with('[')
                            && self.doc.anchor.is_none_or(|at| at <= frame.start)
                        {
                            self.doc.text.truncate(frame.start)
                        } else {
                            self.emit(&format!("]({href})"))
                        }
                    }
                }
                "main" | "article" => {
                    let range = frame.start..self.doc.text.len();
                    let candidate = if n == "main" {
                        &mut self.main
                    } else {
                        &mut self.article
                    };
                    if candidate.as_ref().is_none_or(|v| range.len() > v.len()) {
                        *candidate = Some(range)
                    }
                }
                _ => {}
            }
            if block(n) {
                self.line()
            }
        }
    }
    fn finish(mut self) -> Document {
        while let Some(f) = self.stack.last() {
            let name = f.name.clone();
            self.close(&name)
        }
        let mut doc = self.doc;
        doc.anchor = doc
            .anchor
            .filter(|&a| a < doc.text.len() && doc.text.is_char_boundary(a));
        if !self.title.trim().is_empty() {
            doc.title = Some(self.title.trim().to_owned())
        }
        // Prefer the article unless it is only one card in a much larger main section.
        let main = self.main;
        let article = self
            .article
            .filter(|a| main.as_ref().is_none_or(|m| a.len() * 2 >= m.len()));
        if let Some(range) = article.into_iter().chain(main).find(|r| {
            doc.anchor.is_none_or(|offset| r.contains(&offset))
                && !doc.text[r.clone()].trim().is_empty()
        }) {
            doc.anchor = doc.anchor.map(|v| v - range.start);
            doc.text = doc.text[range].to_owned();
        }
        doc
    }
}

struct Reader<'a> {
    page: RefCell<Page>,
    base: &'a Url,
    anchor: Option<&'a str>,
    cancel: &'a CancellationToken,
}

impl TokenSink for Reader<'_> {
    type Handle = ();
    fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
        let mut page = self.page.borrow_mut();
        if page.stopped || self.cancel.is_cancelled() {
            return TokenSinkResult::Continue;
        }
        match token {
            Token::TagToken(tag) => {
                page.tags += 1;
                if page.tags > MAX_TAGS {
                    page.stopped = true;
                    page.doc.limited = true;
                    return TokenSinkResult::Continue;
                }
                let n = tag.name.as_ref();
                if tag.kind == StartTag {
                    page.open(&tag, self.base, self.anchor);
                    if n == "script" {
                        return TokenSinkResult::RawData(RawKind::ScriptData);
                    }
                    if n == "style" {
                        return TokenSinkResult::RawData(RawKind::Rawtext);
                    }
                    if n == "title" {
                        return TokenSinkResult::RawData(RawKind::Rcdata);
                    }
                } else {
                    page.close(n)
                }
            }
            Token::CharacterTokens(s) => page.text(&s),
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

pub fn extract(
    html: &str,
    base: &Url,
    anchor: Option<&str>,
    cancel: &CancellationToken,
) -> Document {
    let input = BufferQueue::default();
    input.push_back(html.into());
    let tokenizer = Tokenizer::new(
        Reader {
            page: RefCell::default(),
            base,
            anchor,
            cancel,
        },
        Default::default(),
    );
    let _ = tokenizer.feed(&input);
    tokenizer.end();
    tokenizer.sink.page.into_inner().finish()
}
