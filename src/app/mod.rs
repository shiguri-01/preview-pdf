//! Interactive and headless viewer runtime coordinated around one `App` event loop.
//! State mutations flow through owned runtime objects, typed commands, and worker completions.

mod actors;
mod constants;
mod core;
mod event_bus;
mod event_loop;
mod frame_ops;
pub mod headless;
mod input_ops;
mod nav;
mod render_ops;
mod render_runtime;
mod routing;
mod runtime;
mod runtime_driver;
pub(crate) mod scale;
mod state;
pub(crate) mod terminal_session;
mod view_ops;

pub use core::{App, AppBuilder, RunOptions};
pub use headless::{
    HeadlessConfig, HeadlessFrameSnapshot, HeadlessRunReport, HeadlessStep, parse_key_sequence,
};
pub use render_runtime::RenderRuntime;
pub use state::{
    AppState, Mode, Notice, NoticeAction, NoticeLevel, PageLayoutMode, PaletteRequest,
    SpreadCoverPolicy, SpreadDirection, VisiblePageSlots, notice_action_for_error,
};

pub(crate) use headless::HeadlessTerminalSession;
pub(crate) use runtime_driver::{
    RuntimeDriver, RuntimeDriverDecision, RuntimeDriverHandle, RuntimeMetricsSnapshot, RuntimeMode,
    RuntimeObservation, binding_request,
};
