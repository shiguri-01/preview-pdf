use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;

use crate::backend::RgbaFrame;
use crate::render::cache::RenderedPageKey;
use crate::work::WorkClass;

use super::l2_cache::{TerminalFrameKey, TerminalFrameState};
use super::ratatui::RatatuiImagePresenter;
use super::traits::{
    ImagePresenter, PanOffset, PresenterBackgroundEvent, PresenterFeedback, PresenterRenderMode,
    PresenterRenderOptions, Viewport,
};

fn frame() -> RgbaFrame {
    RgbaFrame {
        width: 4,
        height: 4,
        pixels: vec![200; 4 * 4 * 4].into(),
    }
}

fn first_ready_key(presenter: &RatatuiImagePresenter) -> Option<TerminalFrameKey> {
    presenter.state.last_ready_keys.first().copied().flatten()
}

fn first_current_key(presenter: &RatatuiImagePresenter) -> Option<TerminalFrameKey> {
    presenter.state.current_keys.first().copied().flatten()
}

async fn render_until_ready(presenter: &mut RatatuiImagePresenter, area: Rect) {
    let backend = TestBackend::new(20, 10);
    let mut terminal = Terminal::new(backend).expect("test terminal should initialize");
    terminal
        .draw(|frame| {
            presenter
                .render(frame, area, PresenterRenderOptions::default())
                .expect("initial render should pass");
        })
        .expect("draw should pass");

    while presenter.has_pending_work() {
        tokio::time::timeout(Duration::from_secs(2), presenter.recv_background_event())
            .await
            .expect("encode completion event timed out")
            .expect("encode completion event should arrive");
    }

    terminal
        .draw(|frame| {
            presenter
                .render(frame, area, PresenterRenderOptions::default())
                .expect("ready render should pass");
        })
        .expect("draw should pass");

    assert!(
        first_ready_key(presenter).is_some(),
        "presenter should have a ready frame for fallback"
    );
}

#[test]
fn prepare_caches_by_page_and_overlay_stamp() {
    let mut presenter = RatatuiImagePresenter::default();
    let viewport = Viewport {
        x: 0,
        y: 0,
        width: 80,
        height: 24,
    };
    let page_zero = RenderedPageKey::new(1, 0, 1.0);
    let page_one = RenderedPageKey::new(1, 1, 1.0);

    presenter
        .prepare(page_zero, &frame(), viewport, PanOffset::default(), 0, 0)
        .expect("first prepare should pass");
    assert_eq!(presenter.l2_cache_len(), 1);
    assert_eq!(presenter.perf_stats().cache_hit_rate_l2, 0.0);

    // Different page with identical pixels must occupy a distinct cache entry.
    presenter
        .prepare(page_one, &frame(), viewport, PanOffset::default(), 0, 0)
        .expect("second page prepare should pass");
    assert_eq!(presenter.l2_cache_len(), 2);
    assert_eq!(presenter.perf_stats().cache_hit_rate_l2, 0.0);

    // Different overlay stamp on the same page must also miss and allocate a distinct entry.
    presenter
        .prepare(page_zero, &frame(), viewport, PanOffset::default(), 1, 1)
        .expect("overlay prepare should pass");
    assert_eq!(presenter.l2_cache_len(), 3);
    assert_eq!(presenter.perf_stats().cache_hit_rate_l2, 0.0);

    // Repeating an identical key hits the L2 cache without adding an entry.
    presenter
        .prepare(page_zero, &frame(), viewport, PanOffset::default(), 1, 1)
        .expect("repeat prepare should hit cache");
    assert_eq!(presenter.l2_cache_len(), 3);
    assert!(presenter.perf_stats().cache_hit_rate_l2 > 0.0);
}

#[tokio::test]
async fn presenter_renders_after_prepare() {
    let mut presenter = RatatuiImagePresenter::default();
    let viewport = Viewport {
        x: 0,
        y: 0,
        width: 12,
        height: 7,
    };
    presenter
        .prepare(
            RenderedPageKey::new(1, 0, 1.0),
            &frame(),
            viewport,
            PanOffset::default(),
            0,
            0,
        )
        .expect("prepare should pass");

    render_until_ready(&mut presenter, Rect::new(1, 1, 12, 7)).await;

    assert!(presenter.perf_stats().blit_samples >= 1);
}

#[tokio::test]
async fn prefetch_encode_completes_entry_and_clears_pending_work() {
    let mut presenter = RatatuiImagePresenter::default();
    let viewport = Viewport {
        x: 0,
        y: 0,
        width: 12,
        height: 7,
    };
    let rendered_page = RenderedPageKey::new(3, 1, 1.0);
    let key = TerminalFrameKey {
        rendered_page,
        viewport,
        pan: PanOffset::default(),
        overlay_stamp: 0,
    };

    presenter
        .prefetch_encode(
            rendered_page,
            &frame(),
            viewport,
            PanOffset::default(),
            0,
            WorkClass::DirectionalLead,
            1,
        )
        .expect("prefetch should pass");

    assert!(presenter.has_pending_work());

    while presenter.has_pending_work() {
        tokio::time::timeout(Duration::from_secs(2), presenter.recv_background_event())
            .await
            .expect("prefetch encode completion timed out")
            .expect("prefetch encode event should arrive");
    }

    assert!(!presenter.has_pending_work());
    assert!(matches!(
        presenter
            .state
            .l2_cache
            .cached_mut(&key)
            .map(|entry| entry.state()),
        Some(TerminalFrameState::Ready(_))
    ));
}

#[test]
fn prefetch_encode_does_not_change_current_key() {
    let mut presenter = RatatuiImagePresenter::default();
    let viewport = Viewport {
        x: 0,
        y: 0,
        width: 80,
        height: 24,
    };
    let current = RenderedPageKey::new(1, 0, 1.0);
    let prefetch = RenderedPageKey::new(1, 1, 1.0);

    presenter
        .prepare(current, &frame(), viewport, PanOffset::default(), 0, 0)
        .expect("prepare should pass");
    let before = first_current_key(&presenter);

    presenter
        .prefetch_encode(
            prefetch,
            &frame(),
            viewport,
            PanOffset::default(),
            0,
            WorkClass::DirectionalLead,
            1,
        )
        .expect("prefetch should pass");

    assert_eq!(first_current_key(&presenter), before);
}

#[tokio::test]
async fn recv_background_event_requests_redraw_for_current_encode_completion() {
    let mut presenter = RatatuiImagePresenter::default();
    let viewport = Viewport {
        x: 0,
        y: 0,
        width: 12,
        height: 7,
    };
    let area = Rect::new(1, 1, 12, 7);
    presenter
        .prepare(
            RenderedPageKey::new(11, 0, 1.0),
            &frame(),
            viewport,
            PanOffset::default(),
            0,
            1,
        )
        .expect("prepare should pass");

    let backend = TestBackend::new(20, 10);
    let mut terminal = Terminal::new(backend).expect("test terminal should initialize");
    terminal
        .draw(|frame| {
            presenter
                .render(frame, area, PresenterRenderOptions::default())
                .expect("render should pass");
        })
        .expect("draw should pass");

    let event = tokio::time::timeout(Duration::from_secs(2), presenter.recv_background_event())
        .await
        .expect("encode completion event timed out")
        .expect("encode completion event should arrive");

    assert_eq!(
        event,
        PresenterBackgroundEvent::EncodeComplete {
            redraw_requested: true,
        }
    );
}

#[tokio::test]
async fn render_pending_keeps_stale_fallback_when_new_oversize_entry_arrives() {
    let mut presenter = RatatuiImagePresenter::with_cache_limits(8, 32);
    let viewport = Viewport {
        x: 0,
        y: 0,
        width: 12,
        height: 7,
    };
    let area = Rect::new(1, 1, 12, 7);
    let oversize = frame();

    presenter
        .prepare(
            RenderedPageKey::new(9, 1, 0.25),
            &oversize,
            viewport,
            PanOffset::default(),
            0,
            1,
        )
        .expect("preview prepare should pass");
    render_until_ready(&mut presenter, area).await;

    presenter
        .prepare(
            RenderedPageKey::new(9, 1, 1.0),
            &oversize,
            viewport,
            PanOffset::default(),
            0,
            2,
        )
        .expect("full prepare should pass");

    let backend = TestBackend::new(20, 10);
    let mut terminal = Terminal::new(backend).expect("test terminal should initialize");
    let mut result = None;
    terminal
        .draw(|frame| {
            result = Some(presenter.render(
                frame,
                area,
                PresenterRenderOptions::new(true, PresenterRenderMode::Full),
            ));
        })
        .expect("draw should pass");

    let outcome = result
        .expect("render result should be captured")
        .expect("render should succeed");
    assert_eq!(outcome.feedback, PresenterFeedback::Pending);
    assert!(outcome.drew_image);
    assert!(outcome.used_stale_fallback);
}

#[tokio::test]
async fn render_stale_fallback_policy_for_pending_and_failed_entries() {
    let viewport = Viewport {
        x: 0,
        y: 0,
        width: 12,
        height: 7,
    };
    let area = Rect::new(1, 1, 12, 7);

    for (name, fail_entry, allow_stale_fallback, expected_feedback) in [
        (
            "pending with stale fallback allowed",
            false,
            true,
            PresenterFeedback::Pending,
        ),
        (
            "pending with stale fallback disallowed",
            false,
            false,
            PresenterFeedback::Pending,
        ),
        (
            "failed with stale fallback allowed",
            true,
            true,
            PresenterFeedback::Failed,
        ),
        (
            "failed with stale fallback disallowed",
            true,
            false,
            PresenterFeedback::Failed,
        ),
    ] {
        let mut presenter = RatatuiImagePresenter::default();
        presenter
            .prepare(
                RenderedPageKey::new(9, 1, 1.0),
                &frame(),
                viewport,
                PanOffset::default(),
                0,
                1,
            )
            .expect("first prepare should pass");
        render_until_ready(&mut presenter, area).await;

        presenter
            .prepare(
                RenderedPageKey::new(9, 2, 1.0),
                &frame(),
                viewport,
                PanOffset::default(),
                0,
                2,
            )
            .expect("second prepare should pass");
        if fail_entry {
            let key = first_current_key(&presenter).expect("current key should exist");
            presenter
                .state
                .l2_cache
                .set_state(&key, TerminalFrameState::Failed);
        }

        let backend = TestBackend::new(20, 10);
        let mut terminal = Terminal::new(backend).expect("test terminal should initialize");
        let mut result = None;
        terminal
            .draw(|frame| {
                result = Some(presenter.render(
                    frame,
                    area,
                    PresenterRenderOptions::new(allow_stale_fallback, PresenterRenderMode::Full),
                ));
            })
            .expect("draw should pass");

        let outcome = result
            .expect("render result should be captured")
            .expect("render should report feedback");
        assert_eq!(outcome.feedback, expected_feedback, "{name}");
        assert_eq!(outcome.drew_image, allow_stale_fallback, "{name}");
        assert_eq!(outcome.used_stale_fallback, allow_stale_fallback, "{name}");
        assert_eq!(outcome.slots.len(), 1, "{name}");
        assert_eq!(outcome.slots[0].area, area, "{name}");
        assert_eq!(
            outcome.slots[0].used_stale_fallback, allow_stale_fallback,
            "{name}"
        );
    }
}

#[test]
fn render_reports_failed_feedback_when_encode_worker_is_disconnected() {
    let mut presenter = RatatuiImagePresenter::default();
    let viewport = Viewport {
        x: 0,
        y: 0,
        width: 12,
        height: 7,
    };
    let rendered_page = RenderedPageKey::new(7, 1, 1.0);
    presenter
        .prepare(
            rendered_page,
            &frame(),
            viewport,
            PanOffset::default(),
            0,
            0,
        )
        .expect("prepare should pass");
    let key = TerminalFrameKey {
        rendered_page,
        viewport,
        pan: PanOffset::default(),
        overlay_stamp: 0,
    };
    presenter.state.current_keys = vec![Some(key)];
    presenter.shutdown_worker();

    let backend = TestBackend::new(20, 10);
    let mut terminal = Terminal::new(backend).expect("test terminal should initialize");
    let mut result = None;
    terminal
        .draw(|frame| {
            result = Some(presenter.render(
                frame,
                Rect::new(1, 1, 12, 7),
                PresenterRenderOptions::default(),
            ));
        })
        .expect("draw should pass");

    let outcome = result
        .expect("render result should be captured")
        .expect("disconnected worker should be reported as feedback");
    assert_eq!(outcome.feedback, PresenterFeedback::Failed);
    assert!(!outcome.drew_image);
    assert!(matches!(
        presenter
            .state
            .l2_cache
            .cached_mut(&key)
            .map(|entry| entry.state()),
        Some(TerminalFrameState::Failed)
    ));
}
