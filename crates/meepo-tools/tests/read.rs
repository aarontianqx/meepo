//! The `read` tool: windows of lines, the display limits and their continuation notices.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use serde_json::json;
use support::Fixture;

fn numbered(count: usize) -> String {
    (1..=count)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn a_small_file_is_returned_as_it_is() {
    let fx = Fixture::new();
    fx.write_file("a.txt", "one\ntwo\n");
    let out = fx.call("read", json!({"path": "a.txt"})).await;
    assert!(!out.is_error);
    assert_eq!(out.text, "one\ntwo\n");
}

#[tokio::test]
async fn offset_is_one_indexed() {
    let fx = Fixture::new();
    fx.write_file("a.txt", &numbered(10));
    let out = fx.call("read", json!({"path": "a.txt", "offset": 8})).await;
    assert_eq!(out.text, "line 8\nline 9\nline 10");
}

#[tokio::test]
async fn a_limit_that_stops_early_says_how_to_continue() {
    let fx = Fixture::new();
    fx.write_file("a.txt", &numbered(10));
    let out = fx
        .call("read", json!({"path": "a.txt", "offset": 2, "limit": 3}))
        .await;
    assert_eq!(
        out.text,
        "line 2\nline 3\nline 4\n\n[6 more lines in file. Use offset=5 to continue.]"
    );
}

#[tokio::test]
async fn a_limit_past_the_end_adds_no_notice() {
    let fx = Fixture::new();
    fx.write_file("a.txt", &numbered(3));
    let out = fx
        .call("read", json!({"path": "a.txt", "offset": 2, "limit": 50}))
        .await;
    assert_eq!(out.text, "line 2\nline 3");
}

#[tokio::test]
async fn an_offset_past_the_end_is_an_error() {
    let fx = Fixture::new();
    fx.write_file("a.txt", &numbered(3));
    let out = fx.call("read", json!({"path": "a.txt", "offset": 9})).await;
    assert!(out.is_error);
    assert_eq!(out.text, "Offset 9 is beyond end of file (3 lines total)");
}

#[tokio::test]
async fn the_line_limit_cuts_and_names_the_next_offset() {
    let fx = Fixture::new();
    fx.write_file("a.txt", &numbered(2500));
    let out = fx.call("read", json!({"path": "a.txt"})).await;
    assert!(!out.is_error);
    assert!(out.text.starts_with("line 1\nline 2\n"));
    assert!(
        out.text
            .ends_with("line 2000\n\n[Showing lines 1-2000 of 2500. Use offset=2001 to continue.]")
    );
}

#[tokio::test]
async fn the_byte_limit_cuts_on_a_line_boundary() {
    let fx = Fixture::new();
    let line = "x".repeat(99);
    fx.write_file("a.txt", &vec![line.as_str(); 1000].join("\n"));
    let out = fx.call("read", json!({"path": "a.txt"})).await;
    // 512 lines of 100 bytes fit in 50 KiB; the last one has no newline counted twice.
    assert!(
        out.text
            .contains("[Showing lines 1-512 of 1000 (50.0KB limit). Use offset=513 to continue.]")
    );
}

#[tokio::test]
async fn a_first_line_over_the_limit_points_at_bash() {
    let fx = Fixture::new();
    fx.write_file("big.txt", &"y".repeat(60 * 1024));
    let out = fx.call("read", json!({"path": "big.txt"})).await;
    assert_eq!(
        out.text,
        "[Line 1 is 60.0KB, exceeds 50.0KB limit. Use bash: sed -n '1p' big.txt | head -c 51200]"
    );
}

#[tokio::test]
async fn a_missing_file_fails_like_node_does() {
    let fx = Fixture::new();
    let out = fx.call("read", json!({"path": "nope.txt"})).await;
    assert!(out.is_error);
    assert_eq!(
        out.text,
        format!(
            "ENOENT: no such file or directory, access '{}'",
            fx.root().join("nope.txt").display()
        )
    );
}

#[tokio::test]
async fn reading_a_directory_fails() {
    let fx = Fixture::new();
    std::fs::create_dir(fx.root().join("d")).unwrap();
    let out = fx.call("read", json!({"path": "d"})).await;
    assert!(out.is_error);
    assert!(out.text.starts_with("EISDIR"), "{}", out.text);
}

fn write_png(fx: &Fixture, name: &str, width: u32, height: u32) {
    let image = image::RgbImage::from_pixel(width, height, image::Rgb([10, 120, 200]));
    image.save(fx.root().join(name)).unwrap();
}

#[tokio::test]
async fn an_image_is_attached_for_a_model_that_can_see() {
    let fx = Fixture::new();
    write_png(&fx, "p.png", 3000, 1000);
    let out = fx.call("read", json!({"path": "p.png"})).await;
    assert!(!out.is_error, "{}", out.text);
    assert!(out.text.starts_with("Read image file [image/png]"));
    assert!(
        out.text
            .contains("p.png, 3000x1000; shown downscaled to 2048x683]"),
        "{}",
        out.text
    );
    assert_eq!(out.images.len(), 1);
    assert_eq!(out.images[0].mime, "image/jpeg");
    assert!(!out.images[0].data.is_empty());
}

#[tokio::test]
async fn a_text_only_model_gets_a_note_instead_of_the_picture() {
    let fx = Fixture::without_image_input();
    write_png(&fx, "p.png", 10, 10);
    let out = fx.call("read", json!({"path": "p.png"})).await;
    assert!(!out.is_error);
    assert!(out.images.is_empty());
    assert!(
        out.text.contains("does not accept image input"),
        "{}",
        out.text
    );
    assert!(out.text.contains("p.png"), "{}", out.text);
}

#[tokio::test]
async fn an_unreadable_image_is_an_error_the_model_can_act_on() {
    let fx = Fixture::new();
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(&[0u8; 64]);
    std::fs::write(fx.root().join("bad.png"), png).unwrap();
    let out = fx.call("read", json!({"path": "bad.png"})).await;
    assert!(out.is_error);
    assert!(out.images.is_empty());
}

#[tokio::test]
async fn bad_arguments_are_reported_to_the_model() {
    let fx = Fixture::new();
    let out = fx.call("read", json!({"offset": 1})).await;
    assert!(out.is_error);
    assert!(out.text.starts_with("Invalid arguments:"), "{}", out.text);
}
