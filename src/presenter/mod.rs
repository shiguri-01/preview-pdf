mod encode;
mod image_ops;
mod l2_cache;
mod ratatui;
mod terminal_cell;
mod traits;

#[cfg(test)]
mod tests;

pub use ratatui::RatatuiImagePresenter;
#[cfg(test)]
pub use traits::PresenterCaps;
pub use traits::{
    GraphicsProtocol, ImagePresenter, PanOffset, PresenterBackgroundEvent, PresenterFeedback,
    PresenterHorizontalAlign, PresenterRenderMode, PresenterRenderOptions, PresenterRenderOutcome,
    PresenterRenderSlot, PresenterSlot, PresenterSlotOutcome, Viewport,
};
