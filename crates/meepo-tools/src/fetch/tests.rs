use super::*;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};
use tempfile::tempdir;

fn page(html: &str, fragment: &str) -> net::Page {
    net::Page {
        url: Url::parse(&format!("https://example.org/manual{fragment}")).unwrap(),
        format: "html",
        encoding: encoding_rs::UTF_8,
        data: html.as_bytes().to_vec(),
    }
}

#[test]
fn addresses() {
    for ip in [
        "127.0.0.1",
        "::1",
        "::ffff:127.0.0.1",
        "100.64.1.1",
        "169.254.169.254",
        "fc00::1",
        "2002:7f00:1::",
        "0.0.0.0",
        "10.0.0.1",
        "192.0.2.1",
        "2001:db8::1",
    ] {
        assert!(!net::public(ip.parse().unwrap()))
    }
}

#[test]
fn markdown_preserves_structure_without_loading_resources() {
    let dir = tempdir().unwrap();
    let sample = r#"<title>Read me</title><meta name="author" content="Author"><meta property="article:published_time" content="2025-01-01">
 <nav>noise</nav><main><h1>Heading</h1><div hidden>secret</div>
 <article><h2>Parsing</h2><p>See <a href="/ref">docs</a> and <code>foo.bar</code>.</p>
 <script>bad()</script><style>.secret{}</style><p>考试<em>通过</em>。</p>
 <pre><code class="language-python">def main():
    return 3 &lt; 4</code></pre>
 <table><tr><th>Arg</th><th>Type</th></tr><tr><td>name</td><td>str</td></tr></table>
 <img alt="diagram" src="./plot.png"><a href="javascript:void(0)">text</a>
 <math alttext="x + 1"><mi>discarded alternative</mi></math>
 <a href="https://user@example.org/">user link</a><blockquote>quote</blockquote><ol><li>one<ul><li>two</li></ul></li></ol>
 </article></main>"#;
    let result = preview_json(
        page(sample, ""),
        None,
        dir.path(),
        &CancellationToken::new(),
    )
    .unwrap();
    let s = result["content"].as_str().unwrap();
    for good in [
        "## Parsing",
        "[docs](https://example.org/ref)",
        "考试通过。",
        "~~~python\ndef main():\n    return 3 < 4",
        "| Arg | Type |",
        "| --- | --- |",
        "| name | str |",
        "![diagram](https://example.org/plot.png)",
        "x + 1",
        "> quote",
        "1. one\n  - two",
    ] {
        assert!(s.contains(good), "{s} missing {good}")
    }
    for bad in [
        "noise",
        "user@",
        "discarded alternative",
        "javascript",
        "bad()",
        "secret",
    ] {
        assert!(!s.contains(bad))
    }
    assert_eq!(result["author"], "Author");
    assert_eq!(result["published"], "2025-01-01");
    assert_eq!(result["title"], "Read me");
    assert_eq!(result["truncated"], false);
    assert!(result.get("path").is_none());
}

#[test]
fn long_pages_are_addressable_and_never_overwritten() {
    let dir = tempdir().unwrap();
    let text = format!(
        "<main><p>first</p>{}<h2 id='细节'>Last chapter</h2><p>target answer</p></main>",
        "<p>只读资料</p>".repeat(7000)
    );
    let mut paths = vec![];
    for (fragment, focus, matched) in [
        ("#%E7%BB%86%E8%8A%82", "first", "anchor"),
        ("#missing", "target answer", "phrase"),
        ("", "absent", "not_found"),
    ] {
        let res = preview_json(
            page(&text, fragment),
            Some(focus),
            dir.path(),
            &CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(res["truncated"], true);
        assert_eq!(res["match"], matched);
        let path = dir.path().join(res["path"].as_str().unwrap());
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains("first") && saved.contains("target answer"));
        let line = res["startLine"].as_u64().unwrap() as usize;
        let content = res["content"].as_str().unwrap();
        assert!(
            saved
                .lines()
                .nth(line - 1)
                .is_some_and(|l| content.starts_with(l))
        );
        if matched != "not_found" {
            assert!(content.contains("target answer"));
        }
        assert!(!paths.contains(&path));
        paths.push(path);
    }
}

#[test]
fn artifact_failure_retains_preview_and_never_follows_workspace_links() {
    let dir = tempdir().unwrap();
    let outside = tempdir().unwrap();
    fs::create_dir(dir.path().join(".tool-output")).unwrap();
    symlink(outside.path(), dir.path().join(".tool-output/web")).unwrap();
    let result = preview_json(
        page(&"word ".repeat(3000), ""),
        None,
        dir.path(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert!(result.get("path").is_none() && result.get("saveError").is_some());
    assert!(result["content"].as_str().unwrap().starts_with("word"));
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
}

#[test]
fn extraction_limits_and_unreadable_pages_are_explicit() {
    let dir = tempdir().unwrap();
    let sample = format!("hello {}world", "<div>".repeat(200));
    let result = preview_json(
        page(&sample, ""),
        None,
        dir.path(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(result["extractionLimited"], true);
    assert_eq!(
        preview_json(
            page("<script>only()</script>", ""),
            None,
            dir.path(),
            &CancellationToken::new()
        )
        .unwrap_err()
        .error,
        "empty"
    );
    assert_eq!(Fault::http(429).error, "rate_limited");
    assert_eq!(Fault::http(403).error, "access_denied");
    assert_eq!(Fault::http(404).error, "not_found");
}

#[tokio::test]
async fn validation_and_cancellation_are_local() {
    let dir = tempdir().unwrap();
    let tool = FetchUrl::new(dir.path());
    for args in [
        json!({"url":"http://127.0.0.1/private"}),
        json!({"url":"file:///private"}),
        json!({"url":"https://example.org","focus":"  "}),
    ] {
        let out = tool.call("", args, CancellationToken::new()).await;
        assert!(out.is_error && !out.text.contains("private"));
    }
    let cancel = CancellationToken::new();
    cancel.cancel();
    let out = tool
        .call("", json!({"url":"https://example.org"}), cancel)
        .await;
    assert!(out.is_error && out.text.contains("cancelled"));
}

fn preview_json(
    page: net::Page,
    focus: Option<&str>,
    root: &Path,
    cancel: &CancellationToken,
) -> Result<Value, Fault> {
    let s = render(page, focus, root, cancel)?;
    if s.contains(r#""path":"#) {
        let prefix: String = s.chars().take(2000).collect();
        assert!(prefix.contains(".tool-output/web/") && prefix.contains("finalUrl"));
    }
    Ok(serde_json::from_str(&s).unwrap())
}

#[test]
fn heading_beats_an_early_link_and_fallback_handles_unicode() {
    let text = format!(
        "[method](https://example.org/path)\n{}## Method\n答案",
        "目录\n".repeat(5000)
    );
    let found = preview::select(&text, None, false, Some("method"));
    assert!(found.text.contains("答案"));
    let text = format!("{}Target {}", "字".repeat(10000), "字".repeat(10000));
    assert!(
        preview::select(&text, None, false, Some("target"))
            .text
            .contains("Target")
    );
    let result = preview_json(
        page("Please enable JavaScript", ""),
        None,
        Path::new("."),
        &CancellationToken::new(),
    )
    .unwrap();
    assert!(result["warning"].is_string());
}
