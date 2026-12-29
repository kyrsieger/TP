//! Opt-in native clipboard test. The caller must retain/restore the user's clipboard.
use crate::platform;
use clipboard_rs::{Clipboard, ClipboardContent, ClipboardContext};

#[test]
#[ignore = "uses the real system clipboard; run with an isolated clipboard or external backup"]
fn native_history_paste_restores_original_rich_text_and_applies_whitespace_setting() {
    use crate::{
        clipboard, clipboard_text::RichText, storage::settings, test_support::test_store, Store,
    };
    use std::sync::Arc;

    let ctx = ClipboardContext::new().unwrap();
    let store = Arc::new(test_store());
    let change: crate::Changed = Arc::new(|| {});
    let set_options = |store: &Store, trim, plain| {
        let conn = store.db.lock().unwrap();
        let mut config = settings(&conn).unwrap();
        config.remove_trailing_newlines = trim;
        config.paste_as_plain_text = plain;
        conn.execute(
            "UPDATE settings SET value=?1 WHERE key='main'",
            [serde_json::to_string(&config).unwrap()],
        )
        .unwrap();
    };
    set_options(&store, false, false);

    let original = "  Bold, italic, underlined link \r\n";
    let html = "<b style=\"color:red\">  Bold</b>, <i>italic</i>, <a href=\"https://example.com\"><u>underlined link</u></a>&nbsp;<br>";
    let rtf = r"{\rtf1\ansi{\b   Bold}, {\i italic}, {\ul underlined link} \par}";
    let formats = RichText {
        html: Some(html.as_bytes().to_vec()),
        rtf: Some(rtf.as_bytes().to_vec()),
    };
    platform::write_clipboard_text(original, &formats).unwrap();
    let (copied_text, original_formats, _) = platform::read_clipboard_text().unwrap();
    assert_eq!(copied_text, original);
    assert!(original_formats.html.is_some() && original_formats.rtf.is_some());

    clipboard::ingest(&store, &change, &ctx).unwrap();
    let id = store.snapshot().unwrap().records.remove(0).id;
    let dir = store.dir.clone();
    drop(store);
    let store = Arc::new(Store::open(dir.clone()).unwrap());

    platform::write_clipboard_text("different clipboard content", &RichText::default()).unwrap();
    clipboard::write_record(&store, id.clone()).unwrap();
    let (pasted_text, formats, _) = platform::read_clipboard_text().unwrap();
    assert_eq!(pasted_text, original);
    assert_eq!(formats.html, original_formats.html);
    assert_eq!(formats.rtf, original_formats.rtf);

    set_options(&store, false, true);
    clipboard::write_record(&store, id.clone()).unwrap();
    let (pasted_text, formats, _) = platform::read_clipboard_text().unwrap();
    assert_eq!(pasted_text, original);
    assert!(formats.is_empty());
    clipboard::ingest(&store, &change, &ctx).unwrap();

    set_options(&store, true, false);
    clipboard::write_record(&store, id).unwrap();
    assert_eq!(ctx.get_text().unwrap(), original.trim_end());
    let pasted_html = ctx.get_html().unwrap();
    for style in [
        "<b style=\"color:red\">  Bold</b>",
        "<i>italic</i>",
        "href=\"https://example.com\"",
        "<u>underlined link</u>",
    ] {
        assert!(pasted_html.contains(style), "{pasted_html}");
    }
    assert!(!pasted_html.contains("&nbsp;") && !pasted_html.contains("<br>"));
    assert_eq!(
        ctx.get_rich_text().unwrap().trim_end_matches('\0'),
        r"{\rtf1\ansi{\b   Bold}, {\i italic}, {\ul underlined link}}"
    );
    clipboard::ingest(&store, &change, &ctx).unwrap();
    let snapshot = store.snapshot().unwrap();
    assert_eq!(snapshot.records.len(), 1);
    assert_eq!(snapshot.records[0].body, original);
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(windows)]
#[test]
#[ignore = "uses the real system clipboard; run with an external clipboard backup"]
fn native_clean_text_removes_html_document_footer_spaces() {
    let ctx = ClipboardContext::new().unwrap();
    let text = "  first\n    后台常驻";
    ctx.set(vec![
        ClipboardContent::Text(text.into()),
        ClipboardContent::Html("<b style=\"color:red\">  first</b><br>    后台常驻".into()),
    ])
    .unwrap();
    let body_text = || {
        let bytes = ctx.get_buffer("HTML Format").unwrap();
        let source = std::str::from_utf8(&bytes).unwrap().trim_end_matches('\0');
        let start: usize = source
            .lines()
            .find_map(|line| line.strip_prefix("StartHTML:")?.trim().parse().ok())
            .unwrap();
        let end: usize = source
            .lines()
            .find_map(|line| line.strip_prefix("EndHTML:")?.trim().parse().ok())
            .unwrap();
        scraper::Html::parse_document(&source[start..end])
            .select(&scraper::Selector::parse("body").unwrap())
            .next()
            .unwrap()
            .text()
            .collect::<String>()
    };
    assert!(
        body_text().ends_with("\n\n"),
        "fixture must reproduce the two footer newlines"
    );
    assert!(
        platform::normalize_clipboard_text(platform::clipboard_revision(), text, text).unwrap()
    );
    assert_eq!(ctx.get_text().unwrap(), text);
    assert!(!body_text().ends_with(char::is_whitespace));
    assert!(ctx
        .get_html()
        .unwrap()
        .contains("<b style=\"color:red\">  first</b><br>    后台常驻"));
    let revision = platform::clipboard_revision();
    assert!(!platform::normalize_clipboard_text(revision, text, text).unwrap());
    assert_eq!(platform::clipboard_revision(), revision);
}

#[test]
#[ignore = "uses the real system clipboard; run with an external clipboard backup"]
fn native_clipboard_cleanup_preserves_formats_and_rejects_a_newer_copy() {
    let ctx = ClipboardContext::new().unwrap();
    let original = "  TP clipboard test\n\tsecond \r\n";
    ctx.set(vec![
        ClipboardContent::Text(original.into()),
        ClipboardContent::Html("<div style=\"color:red\"><b>  TP clipboard test</b><br>\t<a href=\"https://example.com\">second&nbsp; </a><br></div>".into()),
        ClipboardContent::Rtf(r"{\rtf1\b  TP clipboard test\b0\line\tab second \par}".into()),
        ClipboardContent::Other("TP.ClipboardTest.Metadata".into(), b"keep me".to_vec()),
    ]).unwrap();
    let revision = platform::clipboard_revision();
    assert!(platform::normalize_clipboard_text(revision, original, original.trim_end()).unwrap());
    assert_eq!(ctx.get_text().unwrap(), "  TP clipboard test\n\tsecond");
    let html = ctx.get_html().unwrap();
    assert!(html.contains("style=\"color:red\""));
    assert!(html.contains("<b>  TP clipboard test</b>"));
    assert!(html.contains("href=\"https://example.com\""));
    assert!(!html.contains("&nbsp;"));
    assert!(!html.ends_with("<br></div>"));
    assert_eq!(
        ctx.get_rich_text().unwrap().trim_end_matches('\0'),
        r"{\rtf1\b  TP clipboard test\b0\line\tab second}"
    );
    assert!(ctx
        .get_buffer("TP.ClipboardTest.Metadata")
        .unwrap()
        .starts_with(b"keep me"));
    let stale = platform::clipboard_revision();
    ctx.set_text("newer copy".into()).unwrap();
    assert!(!platform::normalize_clipboard_text(stale, "newer copy", "wrong").unwrap());
    assert_eq!(ctx.get_text().unwrap(), "newer copy");
    ctx.set_text(" \r\n\t".into()).unwrap();
    assert!(
        platform::normalize_clipboard_text(platform::clipboard_revision(), " \r\n\t", "").unwrap()
    );
    assert_eq!(ctx.get_text().unwrap(), "");
}

#[test]
#[ignore = "uses the real system clipboard; run with an external clipboard backup"]
fn native_clean_plain_text_still_removes_html_empty_paragraphs() {
    let ctx = ClipboardContext::new().unwrap();
    let text = "TP rich-only cleanup\n    last line";
    #[cfg(windows)]
    {
        use clipboard_win::{options, raw, register_format, Clipboard as WinClipboard};
        use windows::{
            core::w,
            Win32::Foundation::HWND,
            Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE},
        };
        struct FixtureWindow(HWND);
        impl Drop for FixtureWindow {
            fn drop(&mut self) {
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }
        let owner = FixtureWindow(
            unsafe {
                CreateWindowExW(
                    Default::default(),
                    w!("STATIC"),
                    w!("TP Clipboard Test"),
                    Default::default(),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    None,
                    None,
                )
            }
            .unwrap(),
        );
        let _guard = WinClipboard::new_attempts_for(owner.0 .0, 20).expect("open native fixture");
        raw::empty().expect("empty native fixture");
        raw::set_string_with(text, options::NoClear).expect("write fixture text");
        raw::set_html_with(register_format("HTML Format").unwrap().get(), "<p><strong style=\"color:red\">TP rich-only cleanup</strong></p><p>    <a href=\"https://example.com\">last line</a></p><p></p>", options::NoClear).expect("write fixture HTML");
        raw::set_without_clear(
            register_format("Rich Text Format").unwrap().get(),
            br"{\rtf1\b TP rich-only cleanup\b0\line\tab last line\par}",
        )
        .expect("write fixture RTF");
        raw::set_without_clear(
            register_format("TP.ClipboardTest.Metadata").unwrap().get(),
            b"keep me",
        )
        .expect("write fixture metadata");
    }
    #[cfg(target_os = "macos")]
    ctx.set(vec![
        ClipboardContent::Text(text.into()),
        ClipboardContent::Html("<p><strong style=\"color:red\">TP rich-only cleanup</strong></p><p>    <a href=\"https://example.com\">last line</a></p><p></p>".into()),
        ClipboardContent::Rtf(r"{\rtf1\b TP rich-only cleanup\b0\line\tab last line\par}".into()),
        ClipboardContent::Other("TP.ClipboardTest.Metadata".into(), b"keep me".to_vec()),
    ]).unwrap();
    assert_eq!(
        ctx.get_text().unwrap(),
        text,
        "native fixture must be fully readable before normalization"
    );
    platform::normalize_clipboard_text(platform::clipboard_revision(), text, text).unwrap();
    assert_eq!(ctx.get_text().unwrap(), text);
    let html = ctx.get_html().unwrap();
    assert!(html.contains("<strong style=\"color:red\">"));
    assert!(html.contains("href=\"https://example.com\""));
    assert!(!html.ends_with("<p></p>"));
    assert!(!ctx.get_rich_text().unwrap().contains(r"\par"));
    assert!(ctx
        .get_buffer("TP.ClipboardTest.Metadata")
        .unwrap()
        .starts_with(b"keep me"));
    let revision = platform::clipboard_revision();
    assert!(!platform::normalize_clipboard_text(revision, text, text).unwrap());
    assert_eq!(platform::clipboard_revision(), revision);
}
