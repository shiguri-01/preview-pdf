//! Interactive and headless viewer runtime coordinated around one `App` event loop.
//! State mutations flow through owned runtime objects, typed commands, and worker completions.

mod actors;
mod constants;
mod core;
mod event_bus;
mod event_loop;
mod frame_ops;
#[cfg(any(test, feature = "dev-tools"))]
mod headless;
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

#[cfg(any(test, feature = "dev-tools"))]
pub use core::App;
pub use core::AppBuilder;
#[cfg(test)]
pub use headless::HeadlessRunReport;
#[cfg(any(test, feature = "dev-tools"))]
pub use headless::{HeadlessConfig, HeadlessStep};
#[cfg(feature = "dev-tools")]
pub use headless::{HeadlessFrameSnapshot, parse_key_sequence};
#[cfg(test)]
pub use render_runtime::RenderRuntime;
pub use state::{
    AppState, Mode, Notice, NoticeAction, NoticeLevel, PageLayoutMode, PaletteRequest,
    SpreadCoverPolicy, SpreadDirection, VisiblePageSlots,
};

#[cfg(any(test, feature = "dev-tools"))]
pub(crate) use headless::HeadlessTerminalSession;
#[cfg(any(test, feature = "dev-tools"))]
pub(crate) use runtime_driver::{
    RuntimeDriver, RuntimeDriverDecision, RuntimeDriverHandle, RuntimeMetricsSnapshot, RuntimeMode,
    RuntimeObservation, binding_request,
};
