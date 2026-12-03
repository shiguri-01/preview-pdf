use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::{AppError, AppResult};

use super::options::{
    AppOptions, KeymapOptions, KeymapPreset, RenderOptions, ViewOptions, WatchOptions,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigFileSelection {
    Default,
    Path(PathBuf),
    Disabled,
}

impl ConfigFileSelection {
    pub fn load_options(&self) -> AppResult<AppOptions> {
        match self {
            Self::Default => load_default_app_options(),
            Self::Path(path) => load_options_from_explicit_path(path),
            Self::Disabled => Ok(AppOptions::default()),
        }
    }
}

pub fn load_default_app_options() -> AppResult<AppOptions> {
    let Some(path) = default_config_path() else {
        return Ok(AppOptions::default());
    };
    load_options_from_path_allow_missing(path)
}

pub fn load_options_from_explicit_path(path: impl AsRef<Path>) -> AppResult<AppOptions> {
    read_options_from_path(path.as_ref(), MissingConfigPolicy::Error)
}

#[derive(Debug, Clone, Deserialize, Default, PartialEq)]
#[serde(default)]
struct RawConfig {
    render: RenderOptions,
    view: ViewOptions,
    keymap_preset: Option<KeymapPreset>,
    keymap: Option<Vec<RawKeymapEntry>>,
    watch: WatchOptions,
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

impl RawConfig {
    fn into_options(self) -> AppResult<AppOptions> {
        Ok(AppOptions {
            render: self.render,
            view: self.view,
            keymap: parse_keymap_options(self.keymap_preset, self.keymap)?,
            watch: self.watch,
        })
    }
}

fn parse_keymap_options(
    preset: Option<KeymapPreset>,
    entries: Option<Vec<RawKeymapEntry>>,
) -> AppResult<KeymapOptions> {
    Ok(KeymapOptions {
        preset,
        bindings: entries
            .unwrap_or_default()
            .iter()
            .map(parse_keymap_entry)
            .collect::<AppResult<Vec<_>>>()?,
    })
}

fn parse_keymap_entry(entry: &RawKeymapEntry) -> AppResult<super::keymap::KeymapBinding> {
    let command = match &entry.command {
        RawKeymapCommand::Command(command) => Some(command.as_str()),
        RawKeymapCommand::Unbind(false) => None,
        RawKeymapCommand::Unbind(true) => {
            return Err(AppError::invalid_argument(
                "keymap command must be a command string or false",
            ));
        }
    };
    super::keymap::parse_keymap_binding(&entry.when, &entry.key, command)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MissingConfigPolicy {
    Default,
    Error,
}

fn load_options_from_path_allow_missing(path: impl AsRef<Path>) -> AppResult<AppOptions> {
    read_options_from_path(path.as_ref(), MissingConfigPolicy::Default)
}

fn read_options_from_path(path: &Path, missing: MissingConfigPolicy) -> AppResult<AppOptions> {
    if !path.exists() {
        return match missing {
            MissingConfigPolicy::Default => Ok(AppOptions::default()),
            MissingConfigPolicy::Error => Err(AppError::invalid_argument(format!(
                "config path does not exist: {}",
                path.display()
            ))),
        };
    }
    if !path.is_file() {
        return Err(AppError::invalid_argument(format!(
            "config path is not a regular file: {}",
            path.display()
        )));
    }

    let raw = fs::read_to_string(path).map_err(|source| {
        AppError::io_with_context(source, format!("failed to read config: {}", path.display()))
    })?;
    let parsed = toml::from_str::<RawConfig>(&raw).map_err(|source| {
        AppError::invalid_argument(format!(
            "failed to parse config {}: {source}",
            path.display()
        ))
    })?;
    parsed.into_options()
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
    use std::fs;
    use std::path::PathBuf;
    use std::process;
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::app::{PageLayoutMode, SpreadCoverPolicy, SpreadDirection};
    use crate::command::Command;
    use crate::config::{KeymapBinding, KeymapPreset, KeymapWhen};
    use crate::input::shortcut::ShortcutKey;
    use crate::presenter::GraphicsProtocol;
    use crossterm::event::KeyCode;

    use super::{
        ConfigFileSelection, default_config_path_from_env, load_options_from_explicit_path,
    };

    fn unique_temp_path(suffix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after unix epoch")
            .as_nanos();
        let mut path = std::env::temp_dir();
        path.push(format!("pvf_config_{suffix}_{}_{}", process::id(), nanos));
        path
    }

    #[test]
    fn explicit_config_reads_keymap_entries() {
        let path = unique_temp_path("keymap.toml");
        fs::write(
            &path,
            r#"
            [[keymap]]
            when = "normal"
            key = "<down>"
            command = "next-page"

            [[keymap]]
            when = "normal"
            key = "[count]G"
            command = "goto-page"

            [[keymap]]
            when = "normal"
            key = "j"
            command = false

            [[keymap]]
            when = "palette.input-empty"
            key = "<backspace>"
            command = "close-palette"
            "#,
        )
        .expect("config file should be written");

        let options = load_options_from_explicit_path(&path).expect("config should parse");
        assert_eq!(
            options.keymap.bindings,
            vec![
                KeymapBinding::Exact {
                    when: KeymapWhen::Normal,
                    keys: vec![ShortcutKey::key(KeyCode::Down)],
                    command: Command::NextPage,
                },
                KeymapBinding::NumericPrefix {
                    when: KeymapWhen::Normal,
                    suffix: ShortcutKey::char('G'),
                    command_id: "goto-page",
                },
                KeymapBinding::UnbindExact {
                    when: KeymapWhen::Normal,
                    keys: vec![ShortcutKey::char('j')],
                },
                KeymapBinding::Exact {
                    when: KeymapWhen::PaletteInputEmpty,
                    keys: vec![ShortcutKey::key(KeyCode::Backspace)],
                    command: Command::ClosePalette,
                },
            ]
        );

        fs::remove_file(&path).expect("config file should be removed");
    }

    #[test]
    fn explicit_config_rejects_invalid_keymap_entries() {
        for (name, source, expected_substrings) in [
            (
                "unknown-when",
                r#"
                [[keymap]]
                when = "emacs"
                key = "x"
                command = "next-page"
                "#,
                &["unknown keymap condition"][..],
            ),
            (
                "true-command",
                r#"
                [[keymap]]
                when = "normal"
                key = "j"
                command = true
                "#,
                &["command must be a command string or false"][..],
            ),
            (
                "missing-command",
                r#"
                [[keymap]]
                when = "normal"
                key = "j"
                "#,
                &["missing field `command`"][..],
            ),
            (
                "internal-only",
                r#"
                [[keymap]]
                when = "normal"
                key = "x"
                command = "submit-search needle"
                "#,
                &["internal command"][..],
            ),
            (
                "palette-target-in-normal",
                r#"
                [[keymap]]
                when = "normal"
                key = "x"
                command = "palette.submit"
                "#,
                &["palette.submit", "requires an active palette"][..],
            ),
            (
                "help-target-in-normal",
                r#"
                [[keymap]]
                when = "normal"
                key = "x"
                command = "close-help"
                "#,
                &["close-help", "requires active help"][..],
            ),
        ] {
            let path = unique_temp_path(&format!("bad-keymap-{name}.toml"));
            fs::write(&path, source).expect("config file should be written");

            let err =
                load_options_from_explicit_path(&path).expect_err("config should be rejected");
            let message = err.to_string();
            for expected in expected_substrings {
                assert!(
                    message.contains(expected),
                    "{name}: expected {message:?} to contain {expected:?}"
                );
            }

            fs::remove_file(&path).expect("config file should be removed");
        }
    }

    #[test]
    fn explicit_config_rejects_unknown_enum_values() {
        for (name, source, field, value) in [
            (
                "keymap-preset",
                r#"keymap_preset = "bob""#,
                "keymap_preset",
                "bob",
            ),
            (
                "graphics-protocol",
                r#"
                [render]
                graphics_protocol = "graphics-protocol"
                "#,
                "graphics_protocol",
                "graphics-protocol",
            ),
            (
                "view-layout",
                r#"
                [view]
                initial_layout = "grid"
                "#,
                "initial_layout",
                "grid",
            ),
        ] {
            let path = unique_temp_path(&format!("bad-{name}.toml"));
            fs::write(&path, source).expect("config file should be written");

            let err =
                load_options_from_explicit_path(&path).expect_err("config should be rejected");
            let message = err.to_string();
            assert!(message.contains(field), "{name}: {message}");
            assert!(
                message.contains(&format!("unknown variant `{value}`")),
                "{name}: {message}"
            );

            fs::remove_file(&path).expect("config file should be removed");
        }
    }

    #[test]
    fn explicit_config_preserves_unspecified_fields_as_absent_options() {
        let path = unique_temp_path("partial-options.toml");
        fs::write(
            &path,
            r#"
            [render]
            graphics_protocol = "auto"
            "#,
        )
        .expect("config file should be written");

        let options = load_options_from_explicit_path(&path).expect("options should parse");
        assert_eq!(
            options.render.graphics_protocol,
            Some(GraphicsProtocol::Auto)
        );
        assert_eq!(options.view.initial_page, None);
        assert!(options.keymap.bindings.is_empty());
        assert_eq!(options.watch.enabled, None);

        fs::remove_file(&path).expect("config file should be removed");
    }

    #[test]
    fn explicit_config_reads_all_option_sections() {
        let path = unique_temp_path("all-sections.toml");
        fs::write(
            &path,
            r#"
            keymap_preset = "none"

            [render]
            graphics_protocol = "sixel"

            [view]
            initial_page = 8
            initial_zoom = 1.5
            initial_layout = "spread"
            spread_direction = "rtl"
            spread_cover = "cover"

            [watch]
            enabled = true
            "#,
        )
        .expect("config file should be written");

        let options = load_options_from_explicit_path(&path).expect("options should parse");
        assert_eq!(options.keymap.preset, Some(KeymapPreset::None));
        assert_eq!(
            options.render.graphics_protocol,
            Some(GraphicsProtocol::Sixel)
        );
        assert_eq!(options.view.initial_page, Some(8));
        assert_eq!(options.view.initial_zoom, Some(1.5));
        assert_eq!(options.view.initial_layout, Some(PageLayoutMode::Spread));
        assert_eq!(options.view.spread_direction, Some(SpreadDirection::Rtl));
        assert_eq!(options.view.spread_cover, Some(SpreadCoverPolicy::Cover));
        assert_eq!(options.watch.enabled, Some(true));

        fs::remove_file(&path).expect("config file should be removed");
    }

    #[test]
    fn file_selection_disabled_returns_empty_options() {
        let options = ConfigFileSelection::Disabled
            .load_options()
            .expect("disabled config should not read files");

        assert_eq!(options, super::AppOptions::default());
    }

    #[test]
    fn file_selection_path_requires_existing_file() {
        let missing = unique_temp_path("missing-selection.toml");
        let err = ConfigFileSelection::Path(missing)
            .load_options()
            .expect_err("explicit selection should reject missing paths");

        assert!(
            err.to_string().contains("config path does not exist"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn default_config_path_prefers_env_override_even_when_missing() {
        let explicit = PathBuf::from("/tmp/pvf-explicit-config.toml");
        let found = default_config_path_from_env(
            |key| (key == "PVF_CONFIG_PATH").then(|| OsString::from(&explicit)),
            |_| false,
        );

        assert_eq!(found, Some(explicit));
    }

    #[test]
    fn default_lookup_falls_through_missing_implicit_locations() {
        let xdg = PathBuf::from("/tmp/pvf-xdg-config");
        let home = PathBuf::from("/tmp/pvf-home");
        let appdata = PathBuf::from("/tmp/pvf-appdata");
        let expected = home.join(".config").join("pvf").join("config.toml");

        let found = default_config_path_from_env(
            |key| match key {
                "XDG_CONFIG_HOME" => Some(OsString::from(&xdg)),
                "HOME" => Some(OsString::from(&home)),
                "APPDATA" => Some(OsString::from(&appdata)),
                _ => None,
            },
            |path| path == expected,
        );

        assert_eq!(found, Some(expected));
    }
}
