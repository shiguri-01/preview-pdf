use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::{AppConfig, PartialConfig};
use crate::keymap::parse_keymap_patch;
use crate::pdf::PdfDocument;
use crate::runtime::{HeadlessConfig, HeadlessRunReport, HeadlessStep, run_headless};
use crate::viewer::Mode;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempPdf {
    path: PathBuf,
}

impl TempPdf {
    fn from_bytes(label: &str, bytes: &[u8]) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after unix epoch")
            .as_nanos();
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut path = std::env::temp_dir();
        path.push(format!(
            "pvf_tui_{label}_{}_{}_{}.pdf",
            process::id(),
            nanos,
            counter
        ));
        fs::write(&path, bytes).expect("temp pdf should be written");
        Self { path }
    }

    fn text(label: &str, pages: &[&str]) -> Self {
        Self::from_bytes(label, &build_pdf(pages, &[]))
    }

    fn with_outline(label: &str, pages: &[&str], outline: &[(&str, usize)]) -> Self {
        Self::from_bytes(label, &build_pdf(pages, outline))
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn open_backend(&self) -> Arc<PdfDocument> {
        Arc::new(PdfDocument::open(&self.path).expect("pdf document should open temp pdf"))
    }
}

impl Drop for TempPdf {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn build_pdf(page_texts: &[&str], outline: &[(&str, usize)]) -> Vec<u8> {
    let page_count = page_texts.len().max(1);
    let page_ids: Vec<usize> = (0..page_count).map(|i| 4 + i * 2).collect();
    let outlines_id = 4 + page_count * 2;

    let mut objects = Vec::new();
    if outline.is_empty() {
        objects.push("<< /Type /Catalog /Pages 2 0 R >>".to_string());
    } else {
        objects.push(format!(
            "<< /Type /Catalog /Pages 2 0 R /Outlines {outlines_id} 0 R >>"
        ));
    }

    let kids = page_ids
        .iter()
        .map(|id| format!("{id} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");
    objects.push(format!(
        "<< /Type /Pages /Kids [{kids}] /Count {page_count} >>"
    ));
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string());

    for index in 0..page_count {
        let text = page_texts.get(index).copied().unwrap_or("");
        let escaped = escape_pdf_string(text);
        let stream = format!("BT /F1 14 Tf 36 260 Td ({escaped}) Tj ET");
        let content_id = 5 + index * 2;
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_id} 0 R >>"
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{stream}\nendstream",
            stream.len()
        ));
    }

    if !outline.is_empty() {
        let first_id = outlines_id + 1;
        let last_id = outlines_id + outline.len();
        objects.push(format!(
            "<< /First {first_id} 0 R /Last {last_id} 0 R /Count {} >>",
            outline.len()
        ));
        for (idx, (title, target_page)) in outline.iter().enumerate() {
            let item_id = first_id + idx;
            let page_obj_id = page_ids[*target_page];
            let prev = if idx > 0 {
                format!(" /Prev {} 0 R", item_id - 1)
            } else {
                String::new()
            };
            let next = if idx + 1 < outline.len() {
                format!(" /Next {} 0 R", item_id + 1)
            } else {
                String::new()
            };
            let escaped_title = escape_pdf_string(title);
            objects.push(format!(
                "<< /Title ({escaped_title}) /Parent {outlines_id} 0 R /Dest [{page_obj_id} 0 R /Fit]{prev}{next} >>"
            ));
        }
    }

    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets = vec![0_usize];
    for (index, object) in objects.iter().enumerate() {
        offsets.push(bytes.len());
        bytes.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
    }
    let xref_start = bytes.len();
    bytes.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    bytes.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets.iter().skip(1) {
        bytes.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    bytes.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
            objects.len() + 1,
            xref_start
        )
        .as_bytes(),
    );
    bytes
}

fn escape_pdf_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            _ => out.push(ch),
        }
    }
    out
}

async fn run_scenario(
    doc: Arc<PdfDocument>,
    config: HeadlessConfig,
    steps: Vec<HeadlessStep>,
) -> HeadlessRunReport {
    run_headless(doc, AppConfig::default(), config, steps)
        .await
        .expect("headless scenario should succeed")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn initial_open_renders_first_page_with_image_and_status() {
    let pdf = TempPdf::text("initial", &["Page One", "Page Two", "Page Three"]);
    let report = run_scenario(pdf.open_backend(), HeadlessConfig::default(), Vec::new()).await;

    assert!(!report.exited);
    let frame = &report.final_frame;
    assert_eq!(frame.current_page, 0);
    assert_eq!(frame.page_count, 3);
    assert_eq!(frame.mode, Mode::Normal);
    assert!(
        frame.viewer_has_image,
        "expected initial page to draw image"
    );
    assert!(
        frame.notice.is_none(),
        "unexpected notice: {:?}",
        frame.notice
    );
    assert!(
        frame.status_line().contains("p.1/3"),
        "expected p.1/3 in status line, got: {:?}",
        frame.status_line()
    );
    assert!(
        !frame.screen.contains("error:") && !frame.screen.contains("Could not render"),
        "unexpected error overlay in initial screen:\n{}",
        frame.screen
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keyboard_navigation_updates_page_and_status_bar() {
    let pdf = TempPdf::text("nav", &["Page One", "Page Two", "Page Three"]);
    let steps = vec![
        HeadlessStep::keys("j").expect("j"),
        HeadlessStep::snapshot("after-j"),
        HeadlessStep::keys("k").expect("k"),
        HeadlessStep::snapshot("after-k"),
        HeadlessStep::keys("3G").expect("3G"),
        HeadlessStep::snapshot("after-3G"),
        HeadlessStep::keys("gg").expect("gg"),
        HeadlessStep::snapshot("after-gg"),
        HeadlessStep::keys("G").expect("G"),
        HeadlessStep::snapshot("after-G"),
    ];

    let report = run_scenario(pdf.open_backend(), HeadlessConfig::default(), steps).await;

    for (label, expected_page, expected_status) in [
        ("after-j", 1, "p.2/3"),
        ("after-k", 0, "p.1/3"),
        ("after-3G", 2, "p.3/3"),
        ("after-gg", 0, "p.1/3"),
        ("after-G", 2, "p.3/3"),
    ] {
        let frame = report
            .frame(label)
            .unwrap_or_else(|| panic!("missing snapshot {label}"));
        assert_eq!(frame.current_page, expected_page, "{label} page mismatch");
        assert!(frame.viewer_has_image, "{label} should render page image");
        assert!(
            frame.status_line().contains(expected_status),
            "{label} expected {expected_status} in status line, got: {:?}",
            frame.status_line()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn command_palette_goto_jumps_and_escape_cancels_cleanly() {
    let pdf = TempPdf::text("palette", &["Page One", "Page Two", "Page Three"]);
    let steps = vec![
        HeadlessStep::keys(":").expect("open palette"),
        HeadlessStep::snapshot("palette-open"),
        HeadlessStep::keys("<esc>").expect("close palette"),
        HeadlessStep::snapshot("palette-escaped"),
        HeadlessStep::keys(":goto-page 2<enter>").expect("goto-page 2"),
        HeadlessStep::snapshot("after-goto"),
    ];

    let report = run_scenario(pdf.open_backend(), HeadlessConfig::default(), steps).await;

    let opened = report.frame("palette-open").expect("palette-open snapshot");
    assert_eq!(opened.mode, Mode::Palette);
    assert!(opened.palette_open);
    assert_eq!(opened.current_page, 0);
    assert!(
        opened.screen.contains("Command"),
        "expected Command palette overlay in screen:\n{}",
        opened.screen
    );

    let escaped = report
        .frame("palette-escaped")
        .expect("palette-escaped snapshot");
    assert_eq!(escaped.mode, Mode::Normal);
    assert!(!escaped.palette_open);
    assert_eq!(escaped.current_page, 0);
    assert!(
        !escaped.screen.contains("Command"),
        "expected Command palette overlay to clear on escape:\n{}",
        escaped.screen
    );

    let after_goto = report.frame("after-goto").expect("after-goto snapshot");
    assert_eq!(after_goto.mode, Mode::Normal);
    assert!(!after_goto.palette_open);
    assert_eq!(after_goto.current_page, 1);
    assert!(
        after_goto.status_line().contains("p.2/3"),
        "expected p.2/3 after :goto 2, got: {:?}",
        after_goto.status_line()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn search_flow_finds_matches_navigates_hits_and_cancels_cleanly() {
    let pdf = TempPdf::text(
        "search",
        &[
            "first page alpha target",
            "second page filler text",
            "third page omega target",
        ],
    );
    let steps = vec![
        HeadlessStep::keys("/target<enter>").expect("submit search"),
        HeadlessStep::snapshot("search-done"),
        HeadlessStep::keys("n").expect("first hit"),
        HeadlessStep::snapshot("hit-1"),
        HeadlessStep::keys("n").expect("second hit"),
        HeadlessStep::snapshot("hit-2"),
        HeadlessStep::keys("<esc>").expect("cancel search"),
        HeadlessStep::snapshot("search-canceled"),
    ];

    let report = run_scenario(pdf.open_backend(), HeadlessConfig::default(), steps).await;

    let done = report.frame("search-done").expect("search-done snapshot");
    assert_eq!(done.mode, Mode::Normal);
    assert!(
        done.status_line().contains("SEARCH 2 hits"),
        "expected SEARCH 2 hits in status line, got: {:?}",
        done.status_line()
    );

    let hit1 = report.frame("hit-1").expect("hit-1 snapshot");
    assert_eq!(hit1.current_page, 0);
    assert!(
        hit1.status_line().contains("SEARCH 1/2"),
        "expected SEARCH 1/2 in status line, got: {:?}",
        hit1.status_line()
    );

    let hit2 = report.frame("hit-2").expect("hit-2 snapshot");
    assert_eq!(hit2.current_page, 2);
    assert!(
        hit2.status_line().contains("SEARCH 2/2") && hit2.status_line().contains("p.3/3"),
        "expected SEARCH 2/2 and p.3/3 in status line, got: {:?}",
        hit2.status_line()
    );

    let canceled = report
        .frame("search-canceled")
        .expect("search-canceled snapshot");
    assert_eq!(canceled.mode, Mode::Normal);
    assert!(
        !canceled.status_line().contains("SEARCH"),
        "expected SEARCH indicator cleared after <esc>, got: {:?}",
        canceled.status_line()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn outline_palette_jumps_to_selected_chapter() {
    let pdf = TempPdf::with_outline(
        "outline",
        &["Intro body", "Methods body", "Conclusion body"],
        &[("Introduction", 0), ("Methods", 1), ("Conclusion", 2)],
    );
    let steps = vec![
        HeadlessStep::keys(":outline<enter>").expect("open outline"),
        HeadlessStep::snapshot("outline-open"),
        HeadlessStep::keys("<down><down><enter>").expect("select conclusion"),
        HeadlessStep::snapshot("after-jump"),
    ];

    let report = run_scenario(pdf.open_backend(), HeadlessConfig::default(), steps).await;

    let opened = report.frame("outline-open").expect("outline-open snapshot");
    assert_eq!(opened.mode, Mode::Palette);
    assert!(opened.palette_open);
    assert!(
        opened.screen.contains("Introduction") && opened.screen.contains("Conclusion"),
        "expected outline titles in palette screen:\n{}",
        opened.screen
    );

    let jumped = report.frame("after-jump").expect("after-jump snapshot");
    assert_eq!(jumped.mode, Mode::Normal);
    assert!(!jumped.palette_open);
    assert_eq!(jumped.current_page, 2);
    assert!(
        jumped.status_line().contains("p.3/3"),
        "expected p.3/3 after jumping to Conclusion, got: {:?}",
        jumped.status_line()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn help_overlay_displays_and_closes_on_escape() {
    let pdf = TempPdf::text("help", &["Page One", "Page Two"]);
    let steps = vec![
        HeadlessStep::keys("?").expect("open help"),
        HeadlessStep::snapshot("help-open"),
        HeadlessStep::keys("<esc>").expect("close help"),
        HeadlessStep::snapshot("help-closed"),
    ];

    let report = run_scenario(pdf.open_backend(), HeadlessConfig::default(), steps).await;

    let opened = report.frame("help-open").expect("help-open snapshot");
    assert_eq!(opened.mode, Mode::Help);
    assert!(
        opened.screen.contains("Help") && opened.screen.contains("Navigation"),
        "expected help overlay content, got:\n{}",
        opened.screen
    );

    let closed = report.frame("help-closed").expect("help-closed snapshot");
    assert_eq!(closed.mode, Mode::Normal);
    assert!(closed.viewer_has_image);
    assert!(
        !closed.screen.contains("Navigation"),
        "expected help overlay to clear after <esc>, got:\n{}",
        closed.screen
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_resize_rerenders_cleanly() {
    let pdf = TempPdf::text("resize", &["Page One", "Page Two", "Page Three"]);
    let steps = vec![
        HeadlessStep::snapshot("before-resize"),
        HeadlessStep::resize(60, 20),
        HeadlessStep::snapshot("after-resize"),
    ];

    let report = run_scenario(pdf.open_backend(), HeadlessConfig::default(), steps).await;

    let before = report
        .frame("before-resize")
        .expect("before-resize snapshot");
    assert_eq!((before.width, before.height), (100, 30));
    assert_eq!(before.screen.split('\n').count(), 30);

    let after = report.frame("after-resize").expect("after-resize snapshot");
    assert_eq!((after.width, after.height), (60, 20));
    assert_eq!(after.screen.split('\n').count(), 20);
    assert!(after.viewer_has_image, "expected image after resize");
    assert!(
        after.notice.is_none(),
        "unexpected notice after resize: {:?}",
        after.notice
    );
    assert!(
        after.status_line().contains("p.1/3"),
        "expected status line after resize, got: {:?}",
        after.status_line()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn document_reload_clamps_current_page_and_updates_page_count() {
    let pdf = TempPdf::text("reload", &["Old 1", "Old 2", "Old 3"]);
    // HayroPdfBackend reads bytes into memory on open(), so rewriting the file on
    // disk afterward lets ReloadFile exercise the full reload path from disk.
    let backend = pdf.open_backend();
    fs::write(pdf.path(), build_pdf(&["New 1", "New 2"], &[]))
        .expect("shorter replacement pdf should be written");

    let steps = vec![
        HeadlessStep::keys("3G").expect("goto page 3"),
        HeadlessStep::snapshot("before-reload"),
        HeadlessStep::reload_file(),
        HeadlessStep::snapshot("after-reload"),
    ];

    let report = run_scenario(backend, HeadlessConfig::default(), steps).await;

    let before = report
        .frame("before-reload")
        .expect("before-reload snapshot");
    assert_eq!(before.current_page, 2);
    assert_eq!(before.page_count, 3);
    assert!(
        before.status_line().contains("p.3/3"),
        "expected p.3/3 before reload, got: {:?}",
        before.status_line()
    );

    let after = report.frame("after-reload").expect("after-reload snapshot");
    assert_eq!(after.current_page, 1);
    assert_eq!(after.page_count, 2);
    assert!(
        after.viewer_has_image,
        "expected rendered image after reload"
    );
    assert!(
        after.notice.is_none(),
        "unexpected notice after reload: {:?}",
        after.notice
    );
    assert!(
        after.status_line().contains("p.2/2"),
        "expected clamped p.2/2 after reload, got: {:?}",
        after.status_line()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quit_key_exits_headless_runtime_cleanly() {
    let pdf = TempPdf::text("quit", &["Page One", "Page Two"]);
    let steps = vec![
        HeadlessStep::snapshot("before-quit"),
        HeadlessStep::keys("q").expect("quit"),
    ];

    let report = run_scenario(pdf.open_backend(), HeadlessConfig::default(), steps).await;

    assert!(report.exited, "expected headless runtime to report exited");
    assert!(report.final_frame.exited);
    assert!(report.frame("before-quit").is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn document_reload_updates_open_outline_palette_and_prevents_stale_jump() {
    let pdf = TempPdf::with_outline(
        "reload_outline",
        &["Old 1", "Old 2", "Old 3"],
        &[("Introduction", 0), ("Methods", 1), ("Conclusion", 2)],
    );
    let backend = pdf.open_backend();
    fs::write(
        pdf.path(),
        build_pdf(&["New 1", "New 2"], &[("Alpha", 0), ("Beta", 1)]),
    )
    .expect("replacement pdf should be written");

    let steps = vec![
        HeadlessStep::keys(":outline<enter>").expect("open outline"),
        HeadlessStep::snapshot("before-reload"),
        HeadlessStep::reload_file(),
        HeadlessStep::snapshot("after-reload"),
        HeadlessStep::keys("<down><enter>").expect("select second outline item"),
        HeadlessStep::snapshot("after-jump"),
    ];

    let report = run_scenario(backend, HeadlessConfig::default(), steps).await;

    let before = report.frame("before-reload").expect("before-reload");
    assert!(before.screen.contains("Conclusion"));

    let after_reload = report.frame("after-reload").expect("after-reload");
    assert_eq!(after_reload.page_count, 2);
    assert_eq!(after_reload.mode, Mode::Palette);
    assert!(
        !after_reload.screen.contains("Conclusion"),
        "stale outline item remained after reload:\n{}",
        after_reload.screen
    );
    assert!(
        after_reload.screen.contains("Alpha") && after_reload.screen.contains("Beta"),
        "expected refreshed outline items after reload:\n{}",
        after_reload.screen
    );

    let after_jump = report.frame("after-jump").expect("after-jump");
    assert_eq!(after_jump.mode, Mode::Normal);
    assert!(!after_jump.palette_open);
    assert_eq!(after_jump.current_page, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn help_scroll_clamps_to_bottom_and_scrolls_up_immediately() {
    let pdf = TempPdf::text("help_clamp", &["Page One"]);
    let mut steps = vec![HeadlessStep::keys("?").expect("open help")];
    for _ in 0..80 {
        steps.push(HeadlessStep::keys("j").expect("scroll down"));
    }
    steps.push(HeadlessStep::snapshot("at-bottom"));
    steps.push(HeadlessStep::keys("k").expect("scroll up once"));
    steps.push(HeadlessStep::snapshot("after-one-k"));

    let config = HeadlessConfig {
        height: 16,
        ..HeadlessConfig::default()
    };
    let report = run_scenario(pdf.open_backend(), config, steps).await;
    let at_bottom = report.frame("at-bottom").expect("at-bottom");
    let after_k = report.frame("after-one-k").expect("after-one-k");
    assert_ne!(
        at_bottom.screen, after_k.screen,
        "pressing k once after scrolling past bottom should immediately scroll up"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pan_clamps_to_edge_and_reverses_immediately() {
    let pdf = TempPdf::text("pan_clamp", &["LEFT_TEXT_MARKER"]);
    let mut steps = vec![HeadlessStep::keys(":zoom 4<enter>").expect("zoom 4x")];
    for _ in 0..80 {
        steps.push(HeadlessStep::keys("L").expect("pan right"));
    }
    steps.push(HeadlessStep::snapshot("at-edge"));
    steps.push(HeadlessStep::keys("H").expect("pan left once"));
    steps.push(HeadlessStep::snapshot("after-one-H"));

    let report = run_scenario(pdf.open_backend(), HeadlessConfig::default(), steps).await;
    let at_edge = report.frame("at-edge").expect("at-edge");
    let after_h = report.frame("after-one-H").expect("after-one-H");
    assert_ne!(
        at_edge.screen, after_h.screen,
        "pressing H once after panning past right edge should move image immediately"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opening_help_from_palette_closes_palette_cleanly() {
    let pdf = TempPdf::text("exclusive_overlay", &["Page One"]);
    let binding =
        parse_keymap_patch("palette", "<f1>", Some("help")).expect("keymap binding should parse");
    let mut partial = PartialConfig::default();
    partial.keymap_patches.push(binding);
    let config = partial.resolve().expect("config should resolve");

    let steps = vec![
        HeadlessStep::keys(":").expect("open palette"),
        HeadlessStep::keys("<f1>").expect("open help from palette"),
        HeadlessStep::snapshot("help-active"),
    ];

    let report = run_headless(pdf.open_backend(), config, HeadlessConfig::default(), steps)
        .await
        .expect("headless run should succeed");

    let frame = report.frame("help-active").expect("help-active");
    assert_eq!(frame.mode, Mode::Help);
    assert!(!frame.palette_open, "palette should close when help opens");
    assert!(
        !frame.screen.contains("╭ Command") && !frame.screen.contains("Command ──"),
        "palette overlay should not stay rendered behind help:\n{}",
        frame.screen
    );
}
