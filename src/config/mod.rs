mod file;
pub(crate) mod keymap;
mod options;
mod policy;

pub use file::ConfigFileSelection;
#[cfg(any(test, feature = "dev-tools"))]
pub use file::load_default_app_options;
pub use options::{AppOptions, RenderOptions, ViewOptions, WatchOptions};
#[cfg(test)]
pub use options::{KeymapBinding, KeymapPreset, KeymapWhen};
pub use policy::{
    AppOptionsResolver, EventLoopPolicy, InputPolicy, RenderPolicy, ResolvedAppOptions, ViewPolicy,
    WatchPolicy,
};
