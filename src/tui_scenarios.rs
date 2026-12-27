use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use tempfile::TempPath;
use tokio::sync::mpsc::UnboundedSender;

use crate::config::{AppConfig, PartialConfig};
use crate::error::{AppError, AppResult};
use crate::keymap::parse_keymap_patch;
use crate::metrics::PerfStats;
use crate::pdf::PdfDocument;
use crate::pdf::test_support::{
    build_pdf, build_pdf_with_outline, build_pdf_with_raw_streams, write_temp_pdf,
};
use crate::runtime::{
    DriverDecision, HeadlessConfig, HeadlessFrameSnapshot, HeadlessRunReport, HeadlessStep,
    RuntimeDriver, RuntimeEvent, RuntimeObservation, run_driver, run_headless,
};
use crate::terminal::{GraphicsContext, HeadlessTerminal, HeadlessTerminalHandle};
use crate::viewer::{Mode, NoticeLevel};

struct TempPdf(TempPath);

impl TempPdf {
    fn text(label: &str, pages: &[&str]) -> Self {
        Self(write_temp_pdf(label, &build_pdf(pages)))
    }

    fn with_outline(label: &str, pages: &[&str], outline: &[(&str, usize)]) -> Self {
        Self(write_temp_pdf(
            label,
            &build_pdf_with_outline(pages, outline),
        ))
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn open_backend(&self) -> Arc<PdfDocument> {
        Arc::new(PdfDocument::open(self.path()).expect("pdf document should open temp pdf"))
    }
}

fn status_line(frame: &HeadlessFrameSnapshot) -> &str {
    frame.screen.rsplit('\n').next().unwrap_or("")
}

fn viewer_rows(frame: &HeadlessFrameSnapshot) -> &str {
    frame
        .screen
        .rsplit_once('\n')
        .map_or(frame.screen.as_str(), |(rows, _)| rows)
}

fn snapshot<'a>(report: &'a HeadlessRunReport, label: &str) -> &'a HeadlessFrameSnapshot {
    report
        .frames
        .iter()
        .find(|frame| frame.label == label)
        .unwrap_or_else(|| panic!("missing snapshot {label}"))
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
        status_line(frame).contains("p.1/3"),
        "expected p.1/3 in status line, got: {:?}",
        status_line(frame)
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
        let frame = snapshot(&report, label);
        assert_eq!(frame.current_page, expected_page, "{label} page mismatch");
        assert!(frame.viewer_has_image, "{label} should render page image");
        assert!(
            status_line(frame).contains(expected_status),
            "{label} expected {expected_status} in status line, got: {:?}",
            status_line(frame)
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

    let opened = snapshot(&report, "palette-open");
    assert_eq!(opened.mode, Mode::Palette);
    assert!(opened.palette_open);
    assert_eq!(opened.current_page, 0);
    assert!(
        opened.screen.contains("Command"),
        "expected Command palette overlay in screen:\n{}",
        opened.screen
    );

    let escaped = snapshot(&report, "palette-escaped");
    assert_eq!(escaped.mode, Mode::Normal);
    assert!(!escaped.palette_open);
    assert_eq!(escaped.current_page, 0);
    assert!(
        !escaped.screen.contains("Command"),
        "expected Command palette overlay to clear on escape:\n{}",
        escaped.screen
    );

    let after_goto = snapshot(&report, "after-goto");
    assert_eq!(after_goto.mode, Mode::Normal);
    assert!(!after_goto.palette_open);
    assert_eq!(after_goto.current_page, 1);
    assert!(
        status_line(after_goto).contains("p.2/3"),
        "expected p.2/3 after :goto 2, got: {:?}",
        status_line(after_goto)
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

    let done = snapshot(&report, "search-done");
    assert_eq!(done.mode, Mode::Normal);
    assert!(
        status_line(done).contains("SEARCH 2 hits"),
        "expected SEARCH 2 hits in status line, got: {:?}",
        status_line(done)
    );

    let hit1 = snapshot(&report, "hit-1");
    assert_eq!(hit1.current_page, 0);
    assert!(
        status_line(hit1).contains("SEARCH 1/2"),
        "expected SEARCH 1/2 in status line, got: {:?}",
        status_line(hit1)
    );

    let hit2 = snapshot(&report, "hit-2");
    assert_eq!(hit2.current_page, 2);
    assert!(
        status_line(hit2).contains("SEARCH 2/2") && status_line(hit2).contains("p.3/3"),
        "expected SEARCH 2/2 and p.3/3 in status line, got: {:?}",
        status_line(hit2)
    );

    let canceled = snapshot(&report, "search-canceled");
    assert_eq!(canceled.mode, Mode::Normal);
    assert!(
        !status_line(canceled).contains("SEARCH"),
        "expected SEARCH indicator cleared after <esc>, got: {:?}",
        status_line(canceled)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn search_steps_from_current_page_and_clears_selection_on_manual_navigation() {
    let pdf = TempPdf::text(
        "search_rel",
        &[
            "first page needle",
            "second page filler",
            "third page needle",
            "fourth page needle",
        ],
    );
    let steps = vec![
        HeadlessStep::keys("2G").expect("go to page 2"),
        HeadlessStep::keys("/needle<enter>").expect("submit search"),
        HeadlessStep::keys("n").expect("next hit from page 2 goes forward to page 3"),
        HeadlessStep::snapshot("after-n"),
        HeadlessStep::keys("N").expect("prev hit from page 3 goes back to page 1"),
        HeadlessStep::snapshot("after-N"),
        HeadlessStep::keys("j").expect("manual move off hit clears selected counter"),
        HeadlessStep::snapshot("after-j"),
        HeadlessStep::keys("n").expect("resume forward from page 2 to page 3"),
        HeadlessStep::snapshot("after-resume-n"),
    ];

    let report = run_scenario(pdf.open_backend(), HeadlessConfig::default(), steps).await;

    let after_n = snapshot(&report, "after-n");
    assert_eq!(after_n.current_page, 2);
    assert!(status_line(after_n).contains("SEARCH 2/3"));

    let after_prev = snapshot(&report, "after-N");
    assert_eq!(after_prev.current_page, 0);
    assert!(status_line(after_prev).contains("SEARCH 1/3"));

    let after_j = snapshot(&report, "after-j");
    assert_eq!(after_j.current_page, 1);
    assert!(status_line(after_j).contains("SEARCH 3 hits"));

    let after_resume = snapshot(&report, "after-resume-n");
    assert_eq!(after_resume.current_page, 2);
    assert!(status_line(after_resume).contains("SEARCH 2/3"));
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

    let opened = snapshot(&report, "outline-open");
    assert_eq!(opened.mode, Mode::Palette);
    assert!(opened.palette_open);
    assert!(
        opened.screen.contains("Introduction") && opened.screen.contains("Conclusion"),
        "expected outline titles in palette screen:\n{}",
        opened.screen
    );

    let jumped = snapshot(&report, "after-jump");
    assert_eq!(jumped.mode, Mode::Normal);
    assert!(!jumped.palette_open);
    assert_eq!(jumped.current_page, 2);
    assert!(
        status_line(jumped).contains("p.3/3"),
        "expected p.3/3 after jumping to Conclusion, got: {:?}",
        status_line(jumped)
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

    let config = HeadlessConfig {
        width: 101,
        height: 32,
        ..HeadlessConfig::default()
    };
    let report = run_scenario(pdf.open_backend(), config, steps).await;

    let opened = snapshot(&report, "help-open");
    assert_eq!(opened.mode, Mode::Help);
    assert!(
        opened.screen.contains("Help") && opened.screen.contains("Navigation"),
        "expected help overlay content, got:\n{}",
        opened.screen
    );
    let (top, left) = opened
        .screen
        .lines()
        .enumerate()
        .find_map(|(y, row)| row.chars().position(|ch| ch == '╭').map(|x| (y, x)))
        .expect("help has a top-left corner");
    let (bottom, right) = opened
        .screen
        .lines()
        .enumerate()
        .find_map(|(y, row)| row.chars().position(|ch| ch == '╯').map(|x| (y, x)))
        .expect("help has a bottom-right corner");
    let right_margin = usize::from(opened.width) - 1 - right;
    let bottom_margin = usize::from(opened.height) - 2 - bottom; // Exclude the status row.
    assert_eq!(left.abs_diff(right_margin), 1);
    assert_eq!(top.abs_diff(bottom_margin), 1);

    let closed = snapshot(&report, "help-closed");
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

    let before = snapshot(&report, "before-resize");
    assert_eq!((before.width, before.height), (100, 30));
    assert_eq!(before.screen.split('\n').count(), 30);

    let after = snapshot(&report, "after-resize");
    assert_eq!((after.width, after.height), (60, 20));
    assert_eq!(after.screen.split('\n').count(), 20);
    assert!(after.viewer_has_image, "expected image after resize");
    assert!(
        after.notice.is_none(),
        "unexpected notice after resize: {:?}",
        after.notice
    );
    assert!(
        status_line(after).contains("p.1/3"),
        "expected status line after resize, got: {:?}",
        status_line(after)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn document_reload_clamps_current_page_and_updates_page_count() {
    let pdf = TempPdf::text("reload", &["Old 1", "Old 2", "Old 3"]);
    // PdfDocument reads bytes into memory on open(), so rewriting the file on
    // disk afterward lets ReloadFile exercise the full reload path from disk.
    let backend = pdf.open_backend();
    fs::write(pdf.path(), build_pdf(&["New 1", "New 2"]))
        .expect("shorter replacement pdf should be written");

    let steps = vec![
        HeadlessStep::keys("3G").expect("goto page 3"),
        HeadlessStep::snapshot("before-reload"),
        HeadlessStep::reload_file(),
        HeadlessStep::snapshot("after-reload"),
    ];

    let report = run_scenario(backend, HeadlessConfig::default(), steps).await;

    let before = snapshot(&report, "before-reload");
    assert_eq!(before.current_page, 2);
    assert_eq!(before.page_count, 3);
    assert!(
        status_line(before).contains("p.3/3"),
        "expected p.3/3 before reload, got: {:?}",
        status_line(before)
    );

    let after = snapshot(&report, "after-reload");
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
        status_line(after).contains("p.2/2"),
        "expected clamped p.2/2 after reload, got: {:?}",
        status_line(after)
    );
}

// Two distinct blocks per page so unpanned (top-left) and panned (mid-right) crops differ visibly.
const PAN_MARKER_PAGE_STREAM: &str = "0 0 0 rg 10 230 60 50 re f 120 140 60 40 re f";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn document_reload_keeps_pan_while_visible_pages_remain() {
    let pdf = TempPdf(write_temp_pdf(
        "reload_pan_keep",
        &build_pdf_with_raw_streams(&[PAN_MARKER_PAGE_STREAM, PAN_MARKER_PAGE_STREAM]),
    ));
    let backend = pdf.open_backend();
    fs::write(
        pdf.path(),
        build_pdf_with_raw_streams(&[
            PAN_MARKER_PAGE_STREAM,
            PAN_MARKER_PAGE_STREAM,
            PAN_MARKER_PAGE_STREAM,
        ]),
    )
    .expect("updated 3-page replacement pdf should be written");

    let steps = vec![
        HeadlessStep::keys("2G").expect("goto page 2"),
        HeadlessStep::keys(":zoom 4<enter>").expect("zoom 4x"),
        HeadlessStep::snapshot("unpanned"),
        HeadlessStep::keys(":pan right 60<enter>").expect("pan right"),
        HeadlessStep::keys(":pan down 40<enter>").expect("pan down"),
        HeadlessStep::snapshot("before-reload"),
        HeadlessStep::reload_file(),
        HeadlessStep::snapshot("after-watch-reload"),
        HeadlessStep::keys(":reload<enter>").expect("manual reload"),
        HeadlessStep::snapshot("after-manual-reload"),
    ];
    let report = run_scenario(backend, HeadlessConfig::default(), steps).await;

    let unpanned = snapshot(&report, "unpanned");
    let before = snapshot(&report, "before-reload");
    assert_eq!(before.page_count, 2);
    assert!(
        before.screen.contains('▀') || before.screen.contains('▄'),
        "expected panned viewport to render visible page content:\n{}",
        before.screen
    );
    assert_ne!(
        viewer_rows(before),
        viewer_rows(unpanned),
        "expected panning to change rendered viewport crop"
    );

    for label in ["after-watch-reload", "after-manual-reload"] {
        let after = snapshot(&report, label);
        assert_eq!(after.current_page, 1, "{label}: expected page 2");
        assert_eq!(after.page_count, 3, "{label}: expected reloaded 3-page PDF");
        assert!(
            status_line(after).contains("p.2/3"),
            "{label}: expected p.2/3 in status line, got {:?}",
            status_line(after)
        );
        assert!(
            (after.zoom - 4.0).abs() < 0.001,
            "{label}: expected zoom 4.0, got {}",
            after.zoom
        );
        assert!(after.viewer_has_image, "{label}: expected rendered image");
        assert!(
            after.notice.is_none(),
            "{label}: unexpected notice: {:?}",
            after.notice
        );
        assert_eq!(
            viewer_rows(after),
            viewer_rows(before),
            "{label}: expected reload to keep panned viewport crop"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn document_reload_resets_pan_when_displayed_page_is_removed() {
    let pdf = TempPdf(write_temp_pdf(
        "reload_pan_reset",
        &build_pdf_with_raw_streams(&[
            PAN_MARKER_PAGE_STREAM,
            PAN_MARKER_PAGE_STREAM,
            PAN_MARKER_PAGE_STREAM,
            PAN_MARKER_PAGE_STREAM,
        ]),
    ));
    let backend = pdf.open_backend();
    fs::write(
        pdf.path(),
        build_pdf_with_raw_streams(&[
            PAN_MARKER_PAGE_STREAM,
            PAN_MARKER_PAGE_STREAM,
            PAN_MARKER_PAGE_STREAM,
        ]),
    )
    .expect("shorter replacement pdf should be written");

    let steps = vec![
        HeadlessStep::keys(":layout-spread<enter>").expect("spread layout"),
        HeadlessStep::keys("3G").expect("goto spread pp.3-4"),
        HeadlessStep::keys(":zoom 4<enter>").expect("zoom 4x"),
        HeadlessStep::snapshot("unpanned"),
        HeadlessStep::keys(":pan right 200<enter>").expect("pan onto page 4"),
        HeadlessStep::snapshot("before-reload"),
        HeadlessStep::reload_file(),
        HeadlessStep::snapshot("after-reload"),
    ];
    let report = run_scenario(backend, HeadlessConfig::default(), steps).await;

    let unpanned = snapshot(&report, "unpanned");
    let before = snapshot(&report, "before-reload");
    let after = snapshot(&report, "after-reload");
    assert_ne!(
        viewer_rows(before),
        viewer_rows(unpanned),
        "expected panning to change rendered viewport crop"
    );
    assert_eq!(after.current_page, 2);
    assert_eq!(after.page_count, 3);
    assert!(
        status_line(after).contains("p.3/3"),
        "expected p.3/3 after reload, got {:?}",
        status_line(after)
    );
    assert!((after.zoom - 4.0).abs() < 0.001);
    assert!(after.viewer_has_image);
    assert!(
        viewer_rows(after).contains('▀') || viewer_rows(after).contains('▄'),
        "expected rendered page content after reload:\n{}",
        after.screen
    );
    assert_eq!(
        viewer_rows(after),
        viewer_rows(unpanned),
        "expected pan to reset to origin when a displayed page is removed"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn zoomed_rtl_spread_shows_unpaired_last_page() {
    let pdf = TempPdf(write_temp_pdf(
        "rtl_unpaired_spread",
        &build_pdf_with_raw_streams(&[
            PAN_MARKER_PAGE_STREAM,
            PAN_MARKER_PAGE_STREAM,
            PAN_MARKER_PAGE_STREAM,
        ]),
    ));
    let steps = vec![
        HeadlessStep::keys("3G").expect("goto unpaired last page"),
        HeadlessStep::keys(":zoom 4<enter>").expect("zoom 4x"),
        HeadlessStep::keys(":pan right 60<enter>").expect("pan right in single mode"),
        HeadlessStep::keys(":layout-spread rtl<enter>").expect("switch to rtl spread"),
        HeadlessStep::snapshot("after-rtl-spread"),
    ];
    let report = run_scenario(pdf.open_backend(), HeadlessConfig::default(), steps).await;

    let frame = snapshot(&report, "after-rtl-spread");
    assert_eq!(frame.current_page, 2);
    assert!(
        status_line(frame).contains("p.3/3"),
        "expected p.3/3 in status line, got {:?}",
        status_line(frame)
    );
    assert!((frame.zoom - 4.0).abs() < 0.001);
    assert!(frame.viewer_has_image);
    assert!(
        viewer_rows(frame).contains('▀') || viewer_rows(frame).contains('▄'),
        "expected occupied page content in zoomed RTL unpaired spread:\n{}",
        frame.screen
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
    let _ = snapshot(&report, "before-quit");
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
        build_pdf_with_outline(&["New 1", "New 2"], &[("Alpha", 0), ("Beta", 1)]),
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

    let before = snapshot(&report, "before-reload");
    assert!(before.screen.contains("Conclusion"));

    let after_reload = snapshot(&report, "after-reload");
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

    let after_jump = snapshot(&report, "after-jump");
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
    let at_bottom = snapshot(&report, "at-bottom");
    let after_k = snapshot(&report, "after-one-k");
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
    let at_edge = snapshot(&report, "at-edge");
    let after_h = snapshot(&report, "after-one-H");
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

    let frame = snapshot(&report, "help-active");
    assert_eq!(frame.mode, Mode::Help);
    assert!(!frame.palette_open, "palette should close when help opens");
    assert!(
        !frame.screen.contains("╭ Command") && !frame.screen.contains("Command ──"),
        "palette overlay should not stay rendered behind help:\n{}",
        frame.screen
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jump_history_tracks_jumps_and_supports_back_forward_and_history_palette() {
    let pdf = TempPdf::text("history", &["P1", "P2", "P3", "P4", "P5"]);
    let steps = vec![
        HeadlessStep::keys(":goto-page 3<enter>").expect("jump 3"),
        HeadlessStep::keys(":goto-page 5<enter>").expect("jump 5"),
        HeadlessStep::snapshot("at-5"),
        HeadlessStep::keys("<c-o>").expect("back to 3"),
        HeadlessStep::snapshot("back-3"),
        HeadlessStep::keys("<c-o>").expect("back to 1"),
        HeadlessStep::snapshot("back-1"),
        HeadlessStep::keys("<c-i>").expect("forward to 3"),
        HeadlessStep::snapshot("fwd-3"),
        HeadlessStep::keys(":history<enter>").expect("open history"),
        HeadlessStep::snapshot("history-open"),
        HeadlessStep::keys("<down><enter>").expect("select back entry"),
        HeadlessStep::snapshot("after-palette-jump"),
    ];

    let report = run_scenario(pdf.open_backend(), HeadlessConfig::default(), steps).await;
    assert_eq!(snapshot(&report, "at-5").current_page, 4);
    assert_eq!(snapshot(&report, "back-3").current_page, 2);
    assert_eq!(snapshot(&report, "back-1").current_page, 0);
    assert_eq!(snapshot(&report, "fwd-3").current_page, 2);

    let opened = snapshot(&report, "history-open");
    assert_eq!(opened.mode, Mode::Palette);
    assert!(opened.screen.contains("Navigation History"));

    let jumped = snapshot(&report, "after-palette-jump");
    assert_eq!(jumped.mode, Mode::Normal);
    assert_eq!(jumped.current_page, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spread_layout_and_zoom_commands_update_status_and_render_cleanly() {
    let pdf = TempPdf::text("spread_zoom", &["P1", "P2", "P3", "P4", "P5"]);
    let steps = vec![
        HeadlessStep::keys(":layout-spread rtl cover<enter>").expect("spread rtl cover"),
        HeadlessStep::snapshot("cover"),
        HeadlessStep::keys("j").expect("next spread 1"),
        HeadlessStep::snapshot("spread-1"),
        HeadlessStep::keys("j").expect("next spread 2"),
        HeadlessStep::snapshot("spread-2"),
        HeadlessStep::keys(":layout-single<enter>").expect("single"),
        HeadlessStep::snapshot("single"),
        HeadlessStep::keys("+").expect("zoom in"),
        HeadlessStep::snapshot("zoom-in"),
        HeadlessStep::keys("=").expect("zoom reset"),
        HeadlessStep::snapshot("zoom-reset"),
    ];

    let report = run_scenario(pdf.open_backend(), HeadlessConfig::default(), steps).await;

    let cover = snapshot(&report, "cover");
    assert!(status_line(cover).contains("p.1/5"));
    assert!(cover.viewer_has_image);

    let spread1 = snapshot(&report, "spread-1");
    assert!(status_line(spread1).contains("pp.2-3/5"));
    assert!(spread1.viewer_has_image);

    let spread2 = snapshot(&report, "spread-2");
    assert!(status_line(spread2).contains("pp.4-5/5"));

    let single = snapshot(&report, "single");
    assert!(status_line(single).contains("p.4/5"));

    let zoom_in = snapshot(&report, "zoom-in");
    assert!(zoom_in.zoom > 1.0);
    assert!(!status_line(zoom_in).contains("zoom 1.00x"));

    let zoom_reset = snapshot(&report, "zoom-reset");
    assert!((zoom_reset.zoom - 1.0).abs() < 0.001);
    assert!(status_line(zoom_reset).contains("zoom 1.00x"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn palette_tab_completion_and_input_history_work_across_sessions() {
    let pdf = TempPdf::text("palette_history", &["P1", "P2", "P3"]);
    let steps = vec![
        HeadlessStep::keys(":got<tab>2<enter>").expect("complete goto-page and jump"),
        HeadlessStep::snapshot("after-tab-jump"),
        HeadlessStep::keys("gg").expect("back to page 1"),
        HeadlessStep::keys(":<up><enter>").expect("recall history entry"),
        HeadlessStep::snapshot("after-history-recall"),
        HeadlessStep::keys(":no-such-command<enter>").expect("unknown command"),
        HeadlessStep::snapshot("after-unknown-command"),
        HeadlessStep::keys("<esc>").expect("close palette after unknown"),
        HeadlessStep::keys(":goto-page 999<enter>").expect("out-of-range goto"),
        HeadlessStep::snapshot("after-out-of-range"),
    ];

    let report = run_scenario(pdf.open_backend(), HeadlessConfig::default(), steps).await;

    let tab_jump = snapshot(&report, "after-tab-jump");
    assert_eq!(tab_jump.mode, Mode::Normal);
    assert_eq!(tab_jump.current_page, 1);

    let history_recall = snapshot(&report, "after-history-recall");
    assert_eq!(history_recall.mode, Mode::Normal);
    assert_eq!(history_recall.current_page, 1);

    let unknown = snapshot(&report, "after-unknown-command");
    assert_eq!(unknown.mode, Mode::Palette);
    assert!(unknown.palette_open);

    let out_of_range = snapshot(&report, "after-out-of-range");
    assert_eq!(out_of_range.mode, Mode::Normal);
    assert!(out_of_range.notice.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tiny_terminal_dimensions_render_normal_palette_and_help_without_panicking() {
    let pdf = TempPdf::text("tiny_term", &["Page One", "Page Two"]);
    let steps = vec![
        HeadlessStep::keys(":").expect("open palette"),
        HeadlessStep::snapshot("tiny-palette"),
        HeadlessStep::keys("<esc>").expect("close palette"),
        HeadlessStep::keys("?").expect("open help"),
        HeadlessStep::snapshot("tiny-help"),
        HeadlessStep::keys("<esc>").expect("close help"),
        HeadlessStep::resize(8, 4),
        HeadlessStep::snapshot("tiny-final"),
    ];

    let config = HeadlessConfig {
        width: 16,
        height: 6,
        ..HeadlessConfig::default()
    };
    let report = run_scenario(pdf.open_backend(), config, steps).await;

    for label in ["tiny-palette", "tiny-help"] {
        let frame = snapshot(&report, label);
        let rows: Vec<_> = frame.screen.lines().collect();
        assert!(rows[0].starts_with('╭') && rows[0].ends_with('╮'));
        let viewer_bottom = rows[usize::from(frame.height) - 2];
        assert!(viewer_bottom.starts_with('╰') && viewer_bottom.ends_with('╯'));
    }

    let final_tiny = snapshot(&report, "tiny-final");
    assert_eq!((final_tiny.width, final_tiny.height), (8, 4));
    assert_eq!(final_tiny.mode, Mode::Normal);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_key_sequence_clears_from_status_on_timeout_unbound_and_noop() {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Phase {
        Initial,
        Pending,
        Timeout,
    }

    struct TimeoutStatusDriver {
        handle: HeadlessTerminalHandle,
        phase: Phase,
        deadline: Instant,
        pending_screen: String,
    }

    impl RuntimeDriver for TimeoutStatusDriver {
        type Output = (String, String);

        fn on_iteration(
            &mut self,
            obs: &RuntimeObservation,
            tx: &UnboundedSender<RuntimeEvent>,
        ) -> AppResult<DriverDecision> {
            match self.phase {
                Phase::Initial => {
                    if !obs.system_idle {
                        return Ok(DriverDecision::ContinueUntil(self.deadline));
                    }
                    self.phase = Phase::Pending;
                    self.deadline = Instant::now() + Duration::from_secs(2);
                    tx.send(RuntimeEvent::Input(Event::Key(KeyEvent::new(
                        KeyCode::Char('g'),
                        KeyModifiers::NONE,
                    ))))
                    .map_err(|_| AppError::unsupported("runtime event channel closed"))?;
                    Ok(DriverDecision::Continue)
                }
                Phase::Pending => {
                    if !obs.pending_key_sequence || !obs.system_idle {
                        if Instant::now() >= self.deadline {
                            return Err(AppError::unsupported("timed out waiting for pending key"));
                        }
                        return Ok(DriverDecision::ContinueUntil(self.deadline));
                    }
                    self.pending_screen = self.handle.screen_text();
                    self.phase = Phase::Timeout;
                    self.deadline = Instant::now() + Duration::from_secs(2);
                    Ok(DriverDecision::ContinueUntil(self.deadline))
                }
                Phase::Timeout => {
                    if obs.pending_key_sequence || !obs.system_idle {
                        if Instant::now() >= self.deadline {
                            return Err(AppError::unsupported("timed out waiting for key timeout"));
                        }
                        return Ok(DriverDecision::ContinueUntil(self.deadline));
                    }
                    Ok(DriverDecision::Finish)
                }
            }
        }

        fn on_finish(
            &mut self,
            _obs: RuntimeObservation,
            _perf: PerfStats,
        ) -> AppResult<Self::Output> {
            Ok((
                std::mem::take(&mut self.pending_screen),
                self.handle.screen_text(),
            ))
        }

        fn on_break(&mut self) -> AppResult<Self::Output> {
            Err(AppError::unsupported("driver exited unexpectedly"))
        }
    }

    let pdf = TempPdf::text("key_timeout", &["Page One", "Page Two"]);
    let (terminal, handle) = HeadlessTerminal::new(80, 24).expect("headless terminal");
    let config = AppConfig {
        sequence_timeout: Duration::from_millis(50),
        ..AppConfig::default()
    };
    let (pending_screen, timed_out_screen) = run_driver(
        pdf.open_backend(),
        config,
        terminal,
        GraphicsContext::headless_halfblocks(),
        false,
        TimeoutStatusDriver {
            handle,
            phase: Phase::Initial,
            deadline: Instant::now() + Duration::from_secs(5),
            pending_screen: String::new(),
        },
    )
    .await
    .expect("timeout driver should succeed");

    let pending_status = pending_screen.rsplit('\n').next().unwrap_or("");
    let timed_out_status = timed_out_screen.rsplit('\n').next().unwrap_or("");
    assert!(
        pending_status.contains("keys g"),
        "expected pending keys status while waiting, got: {pending_status:?}"
    );
    assert!(
        !timed_out_status.contains("keys g"),
        "expected keys status to clear on timeout, got: {timed_out_status:?}"
    );

    let report = run_scenario(
        pdf.open_backend(),
        HeadlessConfig::default(),
        vec![
            HeadlessStep::keys("gx").expect("unbound trailing key"),
            HeadlessStep::snapshot("after-unbound"),
            HeadlessStep::keys("gg").expect("noop first-page on page 1"),
            HeadlessStep::snapshot("after-noop-gg"),
        ],
    )
    .await;

    let after_unbound = snapshot(&report, "after-unbound");
    assert!(
        !status_line(after_unbound).contains("keys g"),
        "expected keys status to clear on unbound trailing key, got: {:?}",
        status_line(after_unbound)
    );
    let after_noop = snapshot(&report, "after-noop-gg");
    assert!(
        !status_line(after_noop).contains("keys g"),
        "expected keys status to clear on noop completed sequence, got: {:?}",
        status_line(after_noop)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stdin_document_renders_status_navigates_and_rejects_reload_cleanly() {
    let bytes = build_pdf(&["Page One alpha", "Page Two needle"]);
    let doc = Arc::new(PdfDocument::from_stdin(bytes.as_slice()).expect("stdin pdf should parse"));
    let steps = vec![
        HeadlessStep::snapshot("initial"),
        HeadlessStep::keys("j").expect("j"),
        HeadlessStep::snapshot("after-j"),
        HeadlessStep::keys(":reload<enter>").expect("reload"),
        HeadlessStep::snapshot("after-reload"),
        HeadlessStep::keys("k").expect("k"),
        HeadlessStep::snapshot("after-k"),
    ];

    let report = run_scenario(doc, HeadlessConfig::default(), steps).await;

    let initial = snapshot(&report, "initial");
    assert!(initial.viewer_has_image);
    assert!(initial.notice.is_none());
    assert!(
        status_line(initial).contains("p.1/2") && status_line(initial).contains("<stdin>"),
        "expected p.1/2 and <stdin> in initial status line, got: {:?}",
        status_line(initial)
    );

    let after_j = snapshot(&report, "after-j");
    assert_eq!(after_j.current_page, 1);
    assert!(
        status_line(after_j).contains("p.2/2") && status_line(after_j).contains("<stdin>"),
        "expected p.2/2 and <stdin> after j, got: {:?}",
        status_line(after_j)
    );

    let after_reload = snapshot(&report, "after-reload");
    let notice = after_reload
        .notice
        .as_ref()
        .expect("reload on stdin should emit notice");
    assert_eq!(notice.level, NoticeLevel::Warning);
    assert_eq!(notice.message, "cannot reload a document read from stdin");
    assert!(
        after_reload
            .screen
            .contains("notice: cannot reload a document read from stdin"),
        "expected stdin reload warning in screen:\n{}",
        after_reload.screen
    );

    let after_k = snapshot(&report, "after-k");
    assert_eq!(after_k.current_page, 0);
    assert!(after_k.notice.is_none());
    assert!(
        status_line(after_k).contains("p.1/2") && status_line(after_k).contains("<stdin>"),
        "expected restored <stdin> status line after navigation, got: {:?}",
        status_line(after_k)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unzoomed_viewport_fills_vertical_bounds_and_zoom_out_shrinks_image() {
    let bytes = build_pdf_with_raw_streams(&["0 0 0 rg 0 0 300 8 re f 0 292 300 8 re f"]);
    let pdf = TempPdf(write_temp_pdf("vertical_fit", &bytes));
    let steps = vec![
        HeadlessStep::snapshot("default-zoom"),
        HeadlessStep::keys("--").expect("zoom out to 0.50x"),
        HeadlessStep::snapshot("half-zoom"),
    ];

    let config = HeadlessConfig {
        width: 100,
        height: 30,
        ..HeadlessConfig::default()
    };
    let report = run_scenario(pdf.open_backend(), config, steps).await;

    let image_row_indices = |frame: &HeadlessFrameSnapshot| -> Vec<usize> {
        frame
            .screen
            .lines()
            .take(usize::from(frame.height).saturating_sub(1))
            .enumerate()
            .filter_map(|(row_idx, line)| {
                line.chars()
                    .any(|ch| ch == '▀' || ch == '▄')
                    .then_some(row_idx)
            })
            .collect()
    };

    let default_zoom = snapshot(&report, "default-zoom");
    let default_rows = image_row_indices(default_zoom);
    assert_eq!(
        default_rows.first().copied(),
        Some(0),
        "expected image to reach top row at 1.00x; rows={default_rows:?}"
    );
    assert_eq!(
        default_rows.last().copied(),
        Some(usize::from(default_zoom.height) - 2),
        "expected image to reach bottom viewer row at 1.00x; rows={default_rows:?}"
    );

    let half_zoom = snapshot(&report, "half-zoom");
    let half_rows = image_row_indices(half_zoom);
    let top = half_rows.first().copied().expect("half-zoom top row");
    let bottom = half_rows.last().copied().expect("half-zoom bottom row");
    let span = bottom - top + 1;
    assert!(
        span.abs_diff(15) <= 1,
        "expected ~15-row image span at 0.50x, got {span} ({half_rows:?})"
    );
    assert!(
        top > 0 && bottom < usize::from(half_zoom.height) - 2,
        "expected blank margins above and below 0.50x image; rows={half_rows:?}"
    );
}

#[tokio::test]
async fn link_hints_only_include_annotations_visible_on_screen() {
    let bytes = crate::pdf::test_support::build_pdf_from_objects(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 320 400] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [5 0 R null 6 0 R 999 0 R 7 0 R] >>".into(),
        "<< /Type /Page /Parent 2 0 R >>".into(),
        "<< /Subtype /Link /F 2 /Rect [20 300 80 320] /Dest [3 0 R /Fit] >>".into(),
        "<< /Subtype /Link /F 36 /Rect [20 200 80 220] /A << /S /URI /URI (https://example.org) >> >>".into(),
        "<< /Subtype /Link /F 4 /Rect [20 100 80 120] /Dest [4 0 R /Fit] >>".into(),
    ]);
    let pdf = TempPdf(write_temp_pdf("visible-links", &bytes));
    let doc = pdf.open_backend();
    assert_eq!(doc.links(0).len(), 1);
    let report = run_scenario(
        doc,
        HeadlessConfig::default(),
        vec![HeadlessStep::keys("fa").expect("follow the first visible link")],
    )
    .await;
    assert_eq!(report.final_frame.current_page, 1);
}

fn linked_document() -> Arc<PdfDocument> {
    let stream = "BT /F1 24 Tf 64 326 Td (Examples) Tj /F1 16 Tf -42 -56 Td (See Figure 2.1 for details.) Tj 42 -40 Td (Project website) Tj ET";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [4 0 R 6 0 R] /Count 2 >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 320 400] /Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R /Annots [7 0 R 8 0 R] >>".into(),
        format!("<< /Length {} >>\nstream\n{stream}\nendstream",stream.len()),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 320 400] >>".into(),
        "<< /Type /Annot /Subtype /Link /Rect [55 266 124 284] /Dest [6 0 R /Fit] >>".into(),
        "<< /Type /Annot /Subtype /Link /Rect [64 226 178 244] /A << /S /URI /URI (https://github.com/shiguri-01/preview-pdf) >> >>".into(),
    ];
    let bytes = crate::pdf::test_support::build_pdf_from_objects(&objects);

    let pdf = TempPdf(write_temp_pdf("links", &bytes));
    pdf.open_backend()
}

#[tokio::test]
async fn multi_key_hints_take_input_independently_of_normal_shortcuts() {
    let links = (0..27)
        .map(|i| {
            let y = 750 - 26 * i;
            format!(
                "<< /Subtype /Link /Rect [50 {y} 100 {}] /Dest [4 0 R /Fit] >>",
                y + 16
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    let bytes = crate::pdf::test_support::build_pdf_from_objects(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 400 800] >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /Annots [{links}] >>"),
        "<< /Type /Page /Parent 2 0 R >>".into(),
    ]);
    let pdf = TempPdf(write_temp_pdf("many-links", &bytes));
    let report = run_scenario(
        pdf.open_backend(),
        HeadlessConfig::default(),
        vec![
            HeadlessStep::keys("ffaaa").expect("hold the opening key and first hint character"),
            HeadlessStep::snapshot("partial"),
            HeadlessStep::keys("<esc>").expect("cancel partial input"),
            HeadlessStep::snapshot("cancelled"),
            HeadlessStep::keys("faag").expect("choose hint ag"),
        ],
    )
    .await;
    assert_eq!(snapshot(&report, "partial").mode, Mode::Links);
    assert_eq!(snapshot(&report, "cancelled").mode, Mode::Normal);
    assert_eq!(snapshot(&report, "cancelled").current_page, 0);
    assert_eq!(report.final_frame.current_page, 1);
    assert_eq!(report.final_frame.mode, Mode::Normal);
}

#[tokio::test]
async fn link_hints_wait_for_a_distinct_key_press() {
    let mut repeat = KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE);
    repeat.kind = crossterm::event::KeyEventKind::Repeat;
    let report = run_scenario(
        linked_document(),
        HeadlessConfig::default(),
        vec![
            HeadlessStep::keys("f").expect("show links"),
            HeadlessStep::Key(repeat),
            HeadlessStep::keys("f").expect("held key reported as a press"),
            HeadlessStep::snapshot("awaiting-selection"),
            HeadlessStep::keys("a").expect("choose first link"),
        ],
    )
    .await;
    assert_eq!(snapshot(&report, "awaiting-selection").mode, Mode::Links);
    assert_eq!(report.final_frame.current_page, 1);
}

#[tokio::test]
async fn link_hints_use_the_last_key_of_the_invoking_binding() {
    let mut partial = PartialConfig::default();
    partial
        .keymap_patches
        .push(parse_keymap_patch("normal", "za", Some("links")).expect("bind za"));
    let report = run_headless(
        linked_document(),
        partial.resolve().expect("config"),
        HeadlessConfig::default(),
        vec![
            HeadlessStep::keys("zaaa").expect("hold final key"),
            HeadlessStep::snapshot("waiting"),
            HeadlessStep::keys("s").expect("follow first link"),
        ],
    )
    .await
    .expect("run scenario");
    assert_eq!(snapshot(&report, "waiting").mode, Mode::Links);
    assert_eq!(report.final_frame.current_page, 1);
}

#[tokio::test]
async fn link_hints_accept_selection_after_an_ambiguous_binding_times_out() {
    let mut partial = PartialConfig::default();
    partial
        .keymap_patches
        .push(parse_keymap_patch("normal", "ff", Some("first-page")).expect("bind ff"));
    let mut config = partial.resolve().expect("resolve bindings");
    config.sequence_timeout = Duration::ZERO;
    let report = run_headless(
        linked_document(),
        config,
        HeadlessConfig::default(),
        vec![
            HeadlessStep::keys("f").expect("show links"),
            HeadlessStep::keys("f").expect("hold the key after timeout"),
            HeadlessStep::keys("a").expect("choose first link"),
        ],
    )
    .await
    .expect("run scenario");
    assert_eq!(report.final_frame.current_page, 1);
}

#[tokio::test]
async fn following_a_link_hint_records_the_link_text_and_destination_in_history() {
    let doc = linked_document();
    assert!(
        matches!(&doc.links(0)[1].target,crate::pdf::LinkTarget::Url(url) if url.starts_with("https://"))
    );
    let report = run_scenario(
        doc,
        HeadlessConfig::default(),
        vec![
            HeadlessStep::keys("f").expect("show hints"),
            HeadlessStep::snapshot("hints"),
            HeadlessStep::keys("<esc>a").expect("cancel hints"),
            HeadlessStep::snapshot("cancel"),
            HeadlessStep::keys("fa").expect("follow link"),
            HeadlessStep::snapshot("jump"),
            HeadlessStep::keys("<c-o>").expect("return to source"),
            HeadlessStep::snapshot("source"),
            HeadlessStep::keys("<c-i>:history<enter>").expect("show history after going forward"),
            HeadlessStep::keys("@").expect("filter history by link prefix"),
            HeadlessStep::snapshot("link-history"),
            HeadlessStep::keys("<esc>").expect("close history"),
            HeadlessStep::keys("f").expect("show hints"),
            HeadlessStep::snapshot("empty"),
        ],
    )
    .await;
    assert_eq!(snapshot(&report, "hints").mode, Mode::Links);
    assert_eq!(snapshot(&report, "cancel").mode, Mode::Normal);
    assert_eq!(snapshot(&report, "cancel").current_page, 0);
    assert_eq!(snapshot(&report, "jump").current_page, 1);
    assert_eq!(snapshot(&report, "source").current_page, 0);
    let history = snapshot(&report, "link-history");
    assert_eq!(history.current_page, 1);

    assert!(
        history.screen.lines().any(|line| {
            let row = line.split_whitespace().collect::<Vec<_>>().join(" ");
            row.contains("@Figure 2.1 p.2")
        }),
        "expected only the linked phrase and destination in history:\n{}",
        history.screen
    );
    assert!(status_line(snapshot(&report, "empty")).contains("notice: no visible links"));
}
