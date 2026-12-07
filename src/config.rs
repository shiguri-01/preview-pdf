use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::error::{AppError, AppResult};
use crate::keymap::{
    DEFAULT_SEQUENCE_TIMEOUT, Keymap, KeymapPatch, KeymapPreset, parse_keymap_patch,
};
use crate::viewport::{LayoutMode, PageIndex, SpreadCover, SpreadDirection, ZOOM_MAX, ZOOM_MIN};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum GraphicsProtocol {
    Auto,
    Halfblocks,
    Sixel,
    Kitty,
    Iterm2,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigSource {
    Default,
    Path(PathBuf),
    Disabled,
}

impl ConfigSource {
    pub fn load(&self) -> AppResult<PartialConfig> {
        match self {
            Self::Default => load_default_config(),
            Self::Path(path) => read_config_file(path, true),
            Self::Disabled => Ok(PartialConfig::default()),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct PartialRenderConfig {
    pub graphics_protocol: Option<GraphicsProtocol>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct PartialViewConfig {
    pub initial_page: Option<usize>,
    pub initial_zoom: Option<f32>,
    pub initial_layout: Option<LayoutMode>,
    pub spread_direction: Option<SpreadDirection>,
    pub spread_cover: Option<SpreadCover>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct PartialWatchConfig {
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
struct RawKeymapEntry {
    when: String,
    key: String,
    command: RawKeymapCommand,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
enum RawKeymapCommand {
    Command(String),
    Unbind(bool),
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
struct RawTomlConfig {
    render: PartialRenderConfig,
    view: PartialViewConfig,
    watch: PartialWatchConfig,
    keymap_preset: Option<KeymapPreset>,
    keymap: Option<Vec<RawKeymapEntry>>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PartialConfig {
    pub render: PartialRenderConfig,
    pub view: PartialViewConfig,
    pub watch: PartialWatchConfig,
    pub keymap_preset: Option<KeymapPreset>,
    pub keymap_patches: Vec<KeymapPatch>,
}

impl PartialConfig {
    pub fn merge_over(self, base: Self) -> Self {
        let mut patches = base.keymap_patches;
        patches.extend(self.keymap_patches);
        Self {
            render: PartialRenderConfig {
                graphics_protocol: self
                    .render
                    .graphics_protocol
                    .or(base.render.graphics_protocol),
            },
            view: PartialViewConfig {
                initial_page: self.view.initial_page.or(base.view.initial_page),
                initial_zoom: self.view.initial_zoom.or(base.view.initial_zoom),
                initial_layout: self.view.initial_layout.or(base.view.initial_layout),
                spread_direction: self.view.spread_direction.or(base.view.spread_direction),
                spread_cover: self.view.spread_cover.or(base.view.spread_cover),
            },
            watch: PartialWatchConfig {
                enabled: self.watch.enabled.or(base.watch.enabled),
            },
            keymap_preset: self.keymap_preset.or(base.keymap_preset),
            keymap_patches: patches,
        }
    }

    pub fn resolve(self) -> AppResult<AppConfig> {
        let initial_zoom = match self.view.initial_zoom {
            Some(z) if !z.is_finite() => {
                return Err(AppError::config("initial_zoom must be finite"));
            }
            Some(z) => z.clamp(ZOOM_MIN, ZOOM_MAX),
            None => 1.0,
        };
        let initial_page = PageIndex::new(self.view.initial_page.unwrap_or(1).saturating_sub(1));

        let mut keymap = Keymap::from_preset(self.keymap_preset.unwrap_or(KeymapPreset::Default));
        for patch in self.keymap_patches {
            keymap.apply_patch(patch);
        }

        let worker_threads = std::thread::available_parallelism()
            .map(|n| (n.get() / 2).clamp(2, 4))
            .unwrap_or(3);

        Ok(AppConfig {
            graphics_protocol: self.render.graphics_protocol,
            worker_threads,
            initial_page,
            initial_zoom,
            initial_layout: self.view.initial_layout.unwrap_or(LayoutMode::Single),
            spread_direction: self.view.spread_direction.unwrap_or(SpreadDirection::Ltr),
            spread_cover: self.view.spread_cover.unwrap_or(SpreadCover::Paired),
            watch_enabled: self.watch.enabled.unwrap_or(false),
            watch_settle_delay: Duration::from_millis(500),
            sequence_timeout: DEFAULT_SEQUENCE_TIMEOUT,
            prefetch_pause_after_input: Duration::from_millis(120),
            keymap,
        })
    }
}

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub graphics_protocol: Option<GraphicsProtocol>,
    pub worker_threads: usize,
    pub initial_page: PageIndex,
    pub initial_zoom: f32,
    pub initial_layout: LayoutMode,
    pub spread_direction: SpreadDirection,
    pub spread_cover: SpreadCover,
    pub watch_enabled: bool,
    pub watch_settle_delay: Duration,
    pub sequence_timeout: Duration,
    pub prefetch_pause_after_input: Duration,
    pub keymap: Keymap,
}

impl Default for AppConfig {
    fn default() -> Self {
        PartialConfig::default()
            .resolve()
            .expect("default config must resolve")
    }
}

pub fn load_default_config() -> AppResult<PartialConfig> {
    let Some(path) = default_config_path() else {
        return Ok(PartialConfig::default());
    };
    read_config_file(&path, false)
}

fn read_config_file(path: &Path, require_exists: bool) -> AppResult<PartialConfig> {
    if !path.exists() {
        return if require_exists {
            Err(AppError::config(format!(
                "config path does not exist: {}",
                path.display()
            )))
        } else {
            Ok(PartialConfig::default())
        };
    }
    if !path.is_file() {
        return Err(AppError::config(format!(
            "config path is not a regular file: {}",
            path.display()
        )));
    }

    let raw = fs::read_to_string(path).map_err(|source| {
        AppError::io_with_context(source, format!("failed to read config: {}", path.display()))
    })?;
    parse_toml_config(&raw, path)
}

pub(crate) fn parse_toml_config(raw: &str, path: &Path) -> AppResult<PartialConfig> {
    let parsed: RawTomlConfig = toml::from_str(raw).map_err(|source| {
        AppError::config(format!(
            "failed to parse config {}: {source}",
            path.display()
        ))
    })?;

    let mut keymap_patches = Vec::new();
    for entry in parsed.keymap.unwrap_or_default() {
        let cmd = match &entry.command {
            RawKeymapCommand::Command(s) => Some(s.as_str()),
            RawKeymapCommand::Unbind(false) => None,
            RawKeymapCommand::Unbind(true) => {
                return Err(AppError::config(
                    "keymap command must be a command string or false",
                ));
            }
        };
        keymap_patches.push(parse_keymap_patch(&entry.when, &entry.key, cmd)?);
    }

    Ok(PartialConfig {
        render: parsed.render,
        view: parsed.view,
        watch: parsed.watch,
        keymap_preset: parsed.keymap_preset,
        keymap_patches,
    })
}

pub fn default_config_path() -> Option<PathBuf> {
    default_config_path_from_env(|key| std::env::var_os(key), Path::is_file)
}

fn default_config_path_from_env(
    mut env_var: impl FnMut(&str) -> Option<OsString>,
    is_file: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if let Some(explicit) = env_var("PVF_CONFIG_PATH")
        && !explicit.is_empty()
    {
        return Some(PathBuf::from(explicit));
    }
    if let Some(xdg) = env_var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        let path = PathBuf::from(xdg).join("pvf").join("config.toml");
        if is_file(&path) {
            return Some(path);
        }
    }
    if let Some(home) = env_var("HOME")
        && !home.is_empty()
    {
        let path = PathBuf::from(home)
            .join(".config")
            .join("pvf")
            .join("config.toml");
        if is_file(&path) {
            return Some(path);
        }
    }
    if let Some(appdata) = env_var("APPDATA")
        && !appdata.is_empty()
    {
        let path = PathBuf::from(appdata).join("pvf").join("config.toml");
        if is_file(&path) {
            return Some(path);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    use crate::keymap::ShortcutKey;
    use crate::viewport::{LayoutMode, PageIndex, ZOOM_MAX, ZOOM_MIN};

    use super::{PartialConfig, default_config_path_from_env, parse_toml_config};

    #[test]
    fn toml_and_cli_merge_resolves_view_watch_and_keymap() {
        let file_cfg = parse_toml_config(
            r#"
keymap_preset = "default"

[view]
initial_page = 3
initial_zoom = 1.5
initial_layout = "spread"

[watch]
enabled = true

[[keymap]]
when = "normal"
key = "<down>"
command = "next-page"
"#,
            Path::new("config.toml"),
        )
        .expect("toml should parse");

        let mut cli_cfg = PartialConfig::default();
        cli_cfg.view.initial_page = Some(5);

        let resolved = cli_cfg
            .merge_over(file_cfg)
            .resolve()
            .expect("should resolve");
        assert_eq!(resolved.initial_page, PageIndex(4));
        assert_eq!(resolved.initial_zoom, 1.5);
        assert_eq!(resolved.initial_layout, LayoutMode::Spread);
        assert!(resolved.watch_enabled);
    }

    #[test]
    fn resolve_clamps_zoom_rejects_non_finite_and_handles_zero_page() {
        for bad_zoom in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut cfg = PartialConfig::default();
            cfg.view.initial_zoom = Some(bad_zoom);
            assert!(
                cfg.resolve().is_err(),
                "non-finite zoom {bad_zoom} should fail"
            );
        }

        let mut low = PartialConfig::default();
        low.view.initial_zoom = Some(0.01);
        low.view.initial_page = Some(0);
        let low_resolved = low.resolve().expect("clamped zoom should resolve");
        assert!((low_resolved.initial_zoom - ZOOM_MIN).abs() < f32::EPSILON);
        assert_eq!(low_resolved.initial_page, PageIndex::new(0));

        let mut high = PartialConfig::default();
        high.view.initial_zoom = Some(999.0);
        let high_resolved = high.resolve().expect("clamped zoom should resolve");
        assert!((high_resolved.initial_zoom - ZOOM_MAX).abs() < f32::EPSILON);
    }

    #[test]
    fn parse_toml_config_supports_unbind_and_rejects_invalid_keymap_entries() {
        let parsed = parse_toml_config(
            r#"
[[keymap]]
when = "normal"
key = "j"
command = false
"#,
            Path::new("unbind.toml"),
        )
        .expect("unbind entry should parse");
        let resolved = parsed.resolve().expect("unbind config should resolve");
        assert_eq!(
            resolved
                .keymap
                .keys_for_command(crate::command::CommandId::NextPage),
            Vec::<Vec<ShortcutKey>>::new()
        );

        for bad_toml in [
            r#"
[[keymap]]
when = "normal"
key = "j"
command = true
"#,
            r#"
[[keymap]]
when = "unknown-scope"
key = "j"
command = "quit"
"#,
            r#"
[[keymap]]
when = "normal"
key = "<unclosed"
command = "quit"
"#,
            r#"
[[keymap]]
when = "normal"
key = "j"
command = "unknown-cmd"
"#,
        ] {
            assert!(
                parse_toml_config(bad_toml, Path::new("bad.toml")).is_err(),
                "expected error for TOML:\n{bad_toml}"
            );
        }
    }

    #[test]
    fn default_config_path_follows_env_precedence() {
        let explicit = PathBuf::from("/explicit/pvf.toml");
        let xdg_file = PathBuf::from("/xdg/pvf/config.toml");
        let home_file = PathBuf::from("/home/.config/pvf/config.toml");
        let appdata_file = PathBuf::from("/appdata/pvf/config.toml");

        let from_explicit = default_config_path_from_env(
            |key| match key {
                "PVF_CONFIG_PATH" => Some(OsString::from(&explicit)),
                "XDG_CONFIG_HOME" => Some(OsString::from("/xdg")),
                _ => None,
            },
            |_| true,
        );
        assert_eq!(from_explicit, Some(explicit));

        let from_xdg = default_config_path_from_env(
            |key| match key {
                "PVF_CONFIG_PATH" => Some(OsString::new()),
                "XDG_CONFIG_HOME" => Some(OsString::from("/xdg")),
                "HOME" => Some(OsString::from("/home")),
                _ => None,
            },
            |p| p == xdg_file || p == home_file,
        );
        assert_eq!(from_xdg, Some(xdg_file));

        let from_home_when_xdg_missing = default_config_path_from_env(
            |key| match key {
                "XDG_CONFIG_HOME" => Some(OsString::from("/xdg")),
                "HOME" => Some(OsString::from("/home")),
                "APPDATA" => Some(OsString::from("/appdata")),
                _ => None,
            },
            |p| p == home_file || p == appdata_file,
        );
        assert_eq!(from_home_when_xdg_missing, Some(home_file));

        let from_appdata = default_config_path_from_env(
            |key| match key {
                "HOME" => Some(OsString::from("/home")),
                "APPDATA" => Some(OsString::from("/appdata")),
                _ => None,
            },
            |p| p == appdata_file,
        );
        assert_eq!(from_appdata, Some(appdata_file));

        let none = default_config_path_from_env(|_| None, |_| false);
        assert_eq!(none, None);
    }
}
