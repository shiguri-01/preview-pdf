use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::command::{
    BoundCommand, CommandId, CommandTarget, PaletteKind, PaletteOpenOptions, PanAmount,
    PanDirection, find_command_spec, parse_command_text,
};
use crate::error::{AppError, AppResult};
use crate::viewport::PageIndex;

pub const DEFAULT_SEQUENCE_TIMEOUT: Duration = Duration::from_millis(1000);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ShortcutKey {
    code: KeyCode,
    modifiers: KeyModifiers,
}

impl ShortcutKey {
    pub fn try_new(code: KeyCode, modifiers: KeyModifiers) -> Result<Self, &'static str> {
        if modifiers.intersects(KeyModifiers::SUPER | KeyModifiers::HYPER | KeyModifiers::META) {
            return Err("unsupported key modifiers");
        }
        Ok(Self { code, modifiers })
    }

    pub fn new(code: KeyCode, modifiers: KeyModifiers) -> Self {
        Self::try_new(code, modifiers)
            .expect("ShortcutKey does not support SUPER, HYPER, or META modifiers")
    }

    pub fn key(code: KeyCode) -> Self {
        Self::new(code, KeyModifiers::NONE)
    }

    pub fn ctrl(ch: char) -> Self {
        Self::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
    }

    pub fn char(ch: char) -> Self {
        Self::key(KeyCode::Char(ch))
    }

    pub fn code(self) -> KeyCode {
        self.code
    }

    pub fn modifiers(self) -> KeyModifiers {
        self.modifiers
    }
}

pub fn normalize_key_event(event: KeyEvent) -> Option<ShortcutKey> {
    let mut modifiers = event.modifiers;
    if modifiers.contains(KeyModifiers::META) {
        modifiers.remove(KeyModifiers::META);
        modifiers.insert(KeyModifiers::ALT);
    }
    if modifiers.intersects(KeyModifiers::SUPER | KeyModifiers::HYPER) {
        return None;
    }

    let code = match event.code {
        KeyCode::Char(ch) => {
            if modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
                modifiers.remove(KeyModifiers::SHIFT);
                KeyCode::Char(ch.to_ascii_lowercase())
            } else {
                modifiers.remove(KeyModifiers::SHIFT);
                KeyCode::Char(ch)
            }
        }
        KeyCode::BackTab => {
            modifiers.remove(KeyModifiers::SHIFT);
            KeyCode::BackTab
        }
        other => other,
    };

    ShortcutKey::try_new(code, modifiers).ok()
}

pub fn format_shortcut_key(key: ShortcutKey) -> String {
    let is_back_tab = key.code() == KeyCode::BackTab;
    if let KeyCode::Char(ch) = key.code()
        && !key
            .modifiers()
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT)
        && ch != ' '
    {
        return ch.to_string();
    }

    let has_modifier = is_back_tab
        || key
            .modifiers()
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT);
    let key_text = if is_back_tab {
        "tab".to_string()
    } else {
        match key.code() {
            KeyCode::Backspace => "backspace".to_string(),
            KeyCode::Enter => "enter".to_string(),
            KeyCode::Left => "left".to_string(),
            KeyCode::Right => "right".to_string(),
            KeyCode::Up => "up".to_string(),
            KeyCode::Down => "down".to_string(),
            KeyCode::Home => "home".to_string(),
            KeyCode::End => "end".to_string(),
            KeyCode::PageUp => "pgup".to_string(),
            KeyCode::PageDown => "pgdn".to_string(),
            KeyCode::Tab => "tab".to_string(),
            KeyCode::BackTab => "tab".to_string(),
            KeyCode::Delete => "del".to_string(),
            KeyCode::Insert => "ins".to_string(),
            KeyCode::Esc => "esc".to_string(),
            KeyCode::Char(' ') => "space".to_string(),
            KeyCode::Char(ch) => ch.to_string(),
            KeyCode::F(n) => format!("f{n}"),
            other => format!("{other:?}").to_ascii_lowercase(),
        }
    };

    if !has_modifier {
        return format!("<{key_text}>");
    }

    let mut modifiers = Vec::new();
    if key.modifiers().contains(KeyModifiers::CONTROL) {
        modifiers.push("c");
    }
    if key.modifiers().contains(KeyModifiers::ALT) {
        modifiers.push("m");
    }
    if is_back_tab || key.modifiers().contains(KeyModifiers::SHIFT) {
        modifiers.push("s");
    }
    format!("<{}-{key_text}>", modifiers.join("-"))
}

pub fn format_shortcut_sequence(keys: &[ShortcutKey]) -> String {
    keys.iter()
        .copied()
        .map(format_shortcut_key)
        .collect::<Vec<_>>()
        .join("")
}

pub fn format_shortcut_alternatives_tight(sequences: &[Vec<ShortcutKey>]) -> String {
    sequences
        .iter()
        .map(|seq| format_shortcut_sequence(seq))
        .collect::<Vec<_>>()
        .join("/")
}

pub fn parse_key_sequence(spec: &str) -> AppResult<Vec<ShortcutKey>> {
    if spec.is_empty() {
        return Err(AppError::invalid_argument("key sequence must not be empty"));
    }

    let mut keys = Vec::new();
    let mut chars = spec.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '<' {
            keys.push(ShortcutKey::char(ch));
            continue;
        }
        if chars.peek().is_none() {
            keys.push(ShortcutKey::char('<'));
            continue;
        }

        let mut token = String::new();
        loop {
            let Some(next) = chars.next() else {
                return Err(AppError::invalid_argument(format!(
                    "invalid key sequence {spec:?}: unterminated angle key"
                )));
            };
            if next == '>' {
                break;
            }
            token.push(next);
        }
        keys.push(parse_angle_key(&token)?);
    }
    Ok(keys)
}

fn parse_angle_key(token: &str) -> AppResult<ShortcutKey> {
    if token.is_empty() {
        return Err(AppError::invalid_argument("angle key must not be empty"));
    }
    if token.eq_ignore_ascii_case("lt") {
        return Ok(ShortcutKey::char('<'));
    }
    if token.eq_ignore_ascii_case("comma") {
        return Ok(ShortcutKey::char(','));
    }

    let mut modifiers = KeyModifiers::NONE;
    let mut remaining = token;
    while let Some((head, rest)) = remaining.split_once('-') {
        if head.is_empty() && rest.is_empty() {
            break;
        }
        if rest.is_empty() {
            return Err(AppError::invalid_argument(format!(
                "unknown key name: {token}"
            )));
        }
        let modifier = head.to_ascii_lowercase();
        let bit = match modifier.as_str() {
            "c" | "ctrl" | "control" => KeyModifiers::CONTROL,
            "m" | "alt" => KeyModifiers::ALT,
            "s" | "shift" => KeyModifiers::SHIFT,
            _ => {
                return Err(AppError::invalid_argument(format!(
                    "unknown key modifier: {modifier}"
                )));
            }
        };
        if modifiers.contains(bit) {
            return Err(AppError::invalid_argument(format!(
                "duplicate key modifier: {modifier}"
            )));
        }
        modifiers.insert(bit);
        remaining = rest;
    }

    let key_name = remaining.to_ascii_lowercase();
    let mut code = parse_base_key(&key_name)?;
    if code == KeyCode::Tab && modifiers.contains(KeyModifiers::SHIFT) {
        code = KeyCode::BackTab;
        modifiers.remove(KeyModifiers::SHIFT);
    } else if let KeyCode::Char(ch) = code
        && modifiers.contains(KeyModifiers::SHIFT)
    {
        if ch.is_ascii_alphabetic() {
            if !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
                code = KeyCode::Char(ch.to_ascii_uppercase());
            }
            modifiers.remove(KeyModifiers::SHIFT);
        } else {
            return Err(AppError::invalid_argument(format!(
                "shift modifier is not supported with character key: {token}"
            )));
        }
    }
    ShortcutKey::try_new(code, modifiers).map_err(AppError::invalid_argument)
}

fn parse_base_key(key_name: &str) -> AppResult<KeyCode> {
    Ok(match key_name {
        "backspace" | "bs" => KeyCode::Backspace,
        "enter" | "cr" | "return" => KeyCode::Enter,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pgup" | "pageup" => KeyCode::PageUp,
        "pgdn" | "pagedown" => KeyCode::PageDown,
        "tab" => KeyCode::Tab,
        "backtab" => KeyCode::BackTab,
        "del" | "delete" => KeyCode::Delete,
        "ins" | "insert" => KeyCode::Insert,
        "esc" | "escape" => KeyCode::Esc,
        "space" => KeyCode::Char(' '),
        _ if key_name.chars().count() == 1 => {
            KeyCode::Char(key_name.chars().next().expect("checked single char"))
        }
        _ if key_name.starts_with('f') => {
            let number = key_name[1..]
                .parse::<u8>()
                .map_err(|_| AppError::invalid_argument(format!("unknown key name: {key_name}")))?;
            if number == 0 {
                return Err(AppError::invalid_argument(format!(
                    "unknown key name: {key_name}"
                )));
            }
            KeyCode::F(number)
        }
        _ => {
            return Err(AppError::invalid_argument(format!(
                "unknown key name: {key_name}"
            )));
        }
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyScope {
    Normal,
    NormalSearchActive,
    NormalSearchInactive,
    Help,
    Palette,
    PaletteCommand,
    PaletteSearch,
    PaletteSearchResults,
    PaletteHistory,
    PaletteOutline,
    PaletteWithInputHistory,
    PaletteNoInputHistory,
    PaletteInputEmpty,
    PaletteInputNotEmpty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceMode {
    Links,
    Normal,
    Help,
    Palette(PaletteKind),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyContext {
    pub surface: SurfaceMode,
    pub search_active: bool,
    pub palette_input_empty: bool,
}

impl KeyScope {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "normal" => Some(Self::Normal),
            "normal.search-active" => Some(Self::NormalSearchActive),
            "normal.search-inactive" => Some(Self::NormalSearchInactive),
            "help" => Some(Self::Help),
            "palette" => Some(Self::Palette),
            "palette.command" => Some(Self::PaletteCommand),
            "palette.search" => Some(Self::PaletteSearch),
            "palette.search-results" => Some(Self::PaletteSearchResults),
            "palette.history" => Some(Self::PaletteHistory),
            "palette.outline" => Some(Self::PaletteOutline),
            "palette.with-input-history" => Some(Self::PaletteWithInputHistory),
            "palette.no-input-history" => Some(Self::PaletteNoInputHistory),
            "palette.input-empty" => Some(Self::PaletteInputEmpty),
            "palette.input-not-empty" => Some(Self::PaletteInputNotEmpty),
            _ => None,
        }
    }

    pub const fn specificity(self) -> u8 {
        match self {
            Self::Normal | Self::Help | Self::Palette => 1,
            Self::NormalSearchActive
            | Self::NormalSearchInactive
            | Self::PaletteWithInputHistory
            | Self::PaletteNoInputHistory
            | Self::PaletteInputEmpty
            | Self::PaletteInputNotEmpty => 2,
            Self::PaletteCommand
            | Self::PaletteSearch
            | Self::PaletteSearchResults
            | Self::PaletteHistory
            | Self::PaletteOutline => 3,
        }
    }

    pub const fn target(self) -> CommandTarget {
        match self {
            Self::Normal | Self::NormalSearchActive | Self::NormalSearchInactive => {
                CommandTarget::Any
            }
            Self::Help => CommandTarget::Help,
            _ => CommandTarget::Palette,
        }
    }

    pub fn matches(self, ctx: &KeyContext) -> bool {
        match (self, ctx.surface) {
            (Self::Normal, SurfaceMode::Normal) => true,
            (Self::NormalSearchActive, SurfaceMode::Normal) => ctx.search_active,
            (Self::NormalSearchInactive, SurfaceMode::Normal) => !ctx.search_active,
            (Self::Help, SurfaceMode::Help) => true,
            (Self::Palette, SurfaceMode::Palette(_)) => true,
            (Self::PaletteCommand, SurfaceMode::Palette(PaletteKind::Command)) => true,
            (Self::PaletteSearch, SurfaceMode::Palette(PaletteKind::Search)) => true,
            (Self::PaletteSearchResults, SurfaceMode::Palette(PaletteKind::SearchResults)) => true,
            (Self::PaletteHistory, SurfaceMode::Palette(PaletteKind::History)) => true,
            (Self::PaletteOutline, SurfaceMode::Palette(PaletteKind::Outline)) => true,
            (Self::PaletteWithInputHistory, SurfaceMode::Palette(kind)) => {
                kind.supports_input_history()
            }
            (Self::PaletteNoInputHistory, SurfaceMode::Palette(kind)) => {
                !kind.supports_input_history()
            }
            (Self::PaletteInputEmpty, SurfaceMode::Palette(_)) => ctx.palette_input_empty,
            (Self::PaletteInputNotEmpty, SurfaceMode::Palette(_)) => !ctx.palette_input_empty,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum KeymapPreset {
    #[default]
    Default,
    None,
}

#[derive(Debug, Clone, PartialEq)]
pub enum KeymapPatch {
    BindExact {
        scope: KeyScope,
        keys: Vec<ShortcutKey>,
        command: BoundCommand,
    },
    UnbindExact {
        scope: KeyScope,
        keys: Vec<ShortcutKey>,
    },
    BindNumericGoto {
        scope: KeyScope,
        key: ShortcutKey,
    },
    UnbindNumericGoto {
        scope: KeyScope,
        key: ShortcutKey,
    },
}

pub fn parse_keymap_patch(
    when_text: &str,
    key_text: &str,
    command: Option<&str>,
) -> AppResult<KeymapPatch> {
    let scope = KeyScope::parse(when_text)
        .ok_or_else(|| AppError::config(format!("unknown keymap when condition: {when_text}")))?;

    if let Some(suffix) = key_text.strip_prefix("[count]") {
        let keys = parse_key_sequence(suffix).map_err(|err| AppError::config(err.to_string()))?;
        if keys.len() != 1 {
            return Err(AppError::config(
                "[count] key binding must end with a single key",
            ));
        }
        let key = keys[0];
        if let KeyCode::Char(ch) = key.code()
            && ch.is_ascii_digit()
            && key.modifiers().is_empty()
        {
            return Err(AppError::config(
                "[count] binding suffix must not be a plain digit",
            ));
        }
        return match command {
            Some(cmd_text) => {
                let trimmed = cmd_text.trim();
                let spec = find_command_spec(trimmed)
                    .ok_or_else(|| AppError::config(format!("unknown command id: {trimmed}")))?;
                if spec.id != CommandId::GotoPage {
                    return Err(AppError::config(
                        "[count] key binding currently only supports goto-page",
                    ));
                }
                if scope.target() != CommandTarget::Any {
                    return Err(AppError::config(
                        "goto-page is unavailable in this keymap scope",
                    ));
                }
                Ok(KeymapPatch::BindNumericGoto { scope, key })
            }
            None => Ok(KeymapPatch::UnbindNumericGoto { scope, key }),
        };
    }

    let keys = parse_key_sequence(key_text).map_err(|err| AppError::config(err.to_string()))?;
    match command {
        Some(cmd_text) => {
            let cmd =
                parse_command_text(cmd_text).map_err(|err| AppError::config(err.to_string()))?;
            let spec = cmd.spec();
            if spec.target != CommandTarget::Any && spec.target != scope.target() {
                return Err(AppError::config(format!(
                    "{} is unavailable in this keymap scope",
                    spec.name
                )));
            }
            if spec.requires_search && matches!(scope, KeyScope::NormalSearchInactive) {
                return Err(AppError::config(format!(
                    "{} requires an active search",
                    spec.name
                )));
            }
            if spec.requires_palette_input_history
                && matches!(
                    scope,
                    KeyScope::PaletteNoInputHistory
                        | KeyScope::PaletteSearchResults
                        | KeyScope::PaletteHistory
                        | KeyScope::PaletteOutline
                )
            {
                return Err(AppError::config(format!(
                    "{} requires a palette with input history",
                    spec.name
                )));
            }
            Ok(KeymapPatch::BindExact {
                scope,
                keys,
                command: cmd,
            })
        }
        None => Ok(KeymapPatch::UnbindExact { scope, keys }),
    }
}

#[derive(Debug, Clone)]
struct ExactBinding {
    scope: KeyScope,
    keys: Vec<ShortcutKey>,
    command: BoundCommand,
    order: u64,
}

#[derive(Debug, Clone)]
struct NumericBinding {
    scope: KeyScope,
    key: ShortcutKey,
}

#[derive(Debug, Clone)]
pub struct Keymap {
    exact: Vec<ExactBinding>,
    numeric_goto: Vec<NumericBinding>,
    next_order: u64,
}

impl Default for Keymap {
    fn default() -> Self {
        Self::from_preset(KeymapPreset::Default)
    }
}

impl Keymap {
    pub fn empty() -> Self {
        Self {
            exact: Vec::new(),
            numeric_goto: Vec::new(),
            next_order: 0,
        }
    }

    pub fn from_preset(preset: KeymapPreset) -> Self {
        match preset {
            KeymapPreset::None => Self::empty(),
            KeymapPreset::Default => build_default_keymap(),
        }
    }

    pub fn apply_patch(&mut self, patch: KeymapPatch) {
        match patch {
            KeymapPatch::BindExact {
                scope,
                keys,
                command,
            } => self.bind_exact(scope, keys, command),
            KeymapPatch::UnbindExact { scope, keys } => {
                self.exact.retain(|b| !(b.scope == scope && b.keys == keys));
            }
            KeymapPatch::BindNumericGoto { scope, key } => self.bind_numeric_goto(scope, key),
            KeymapPatch::UnbindNumericGoto { scope, key } => {
                self.numeric_goto
                    .retain(|b| !(b.scope == scope && b.key == key));
            }
        }
    }

    pub fn bind_exact(&mut self, scope: KeyScope, keys: Vec<ShortcutKey>, command: BoundCommand) {
        self.exact.retain(|b| !(b.scope == scope && b.keys == keys));
        self.next_order += 1;
        self.exact.push(ExactBinding {
            scope,
            keys,
            command,
            order: self.next_order,
        });
    }

    pub fn bind_numeric_goto(&mut self, scope: KeyScope, key: ShortcutKey) {
        self.numeric_goto
            .retain(|b| !(b.scope == scope && b.key == key));
        self.numeric_goto.push(NumericBinding { scope, key });
    }

    pub fn keys_for_command(&self, id: CommandId) -> Vec<Vec<ShortcutKey>> {
        self.exact
            .iter()
            .filter(|b| b.command.id() == id)
            .map(|b| b.keys.clone())
            .collect()
    }

    pub fn keys_for_command_in(&self, id: CommandId, ctx: &KeyContext) -> Vec<Vec<ShortcutKey>> {
        self.exact
            .iter()
            .filter(|b| {
                b.command.id() == id
                    && b.scope.matches(ctx)
                    && self
                        .match_exact(&b.keys, ctx)
                        .command
                        .as_ref()
                        .is_some_and(|resolved| resolved.id() == id)
            })
            .map(|b| b.keys.clone())
            .collect()
    }

    pub fn numeric_goto_keys(&self) -> Vec<ShortcutKey> {
        self.numeric_goto.iter().map(|b| b.key).collect()
    }

    pub fn has_numeric_goto_in(&self, ctx: &KeyContext) -> bool {
        self.numeric_goto.iter().any(|b| b.scope.matches(ctx))
    }

    fn match_exact(&self, buffer: &[ShortcutKey], ctx: &KeyContext) -> ExactMatch {
        let mut best: Option<&ExactBinding> = None;
        let mut has_longer_prefix = false;

        for binding in &self.exact {
            if !binding.scope.matches(ctx) {
                continue;
            }
            if binding.keys == buffer {
                let replace = best.is_none_or(|cur| {
                    (binding.scope.specificity(), binding.order)
                        > (cur.scope.specificity(), cur.order)
                });
                if replace {
                    best = Some(binding);
                }
            } else if binding.keys.len() > buffer.len() && binding.keys.starts_with(buffer) {
                has_longer_prefix = true;
            }
        }

        ExactMatch {
            command: best.map(|b| b.command.clone()),
            has_longer_prefix,
        }
    }

    fn match_numeric_goto(&self, key: ShortcutKey, ctx: &KeyContext) -> bool {
        self.numeric_goto
            .iter()
            .any(|b| b.key == key && b.scope.matches(ctx))
    }
}

struct ExactMatch {
    command: Option<BoundCommand>,
    has_longer_prefix: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum KeyResolution {
    Hint(Option<char>),
    Ignored,
    Dispatch(BoundCommand),
    Pending,
    Cleared,
    Unbound(KeyEvent),
}

#[derive(Debug, Clone, PartialEq)]
pub enum TimeoutResolution {
    NotDue,
    Cleared,
    Dispatch(BoundCommand),
}

pub struct SequenceResolver {
    keymap: Keymap,
    timeout: Duration,
    pending_keys: Vec<ShortcutKey>,
    pending_count: Option<u32>,
    started_at: Option<Instant>,
    last_context: Option<KeyContext>,
}

impl SequenceResolver {
    pub fn new(keymap: Keymap, timeout: Duration) -> Self {
        Self {
            keymap,
            timeout,
            pending_keys: Vec::new(),
            pending_count: None,
            started_at: None,
            last_context: None,
        }
    }

    pub fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    pub fn has_pending(&self) -> bool {
        !self.pending_keys.is_empty() || self.pending_count.is_some()
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.has_pending()
            .then(|| self.started_at.map(|start| start + self.timeout))
            .flatten()
    }

    pub fn pending_status(&self) -> Option<String> {
        if !self.has_pending() {
            return None;
        }
        let mut text = String::from("keys ");
        if let Some(count) = self.pending_count {
            text.push_str(&count.to_string());
        }
        text.push_str(&format_shortcut_sequence(&self.pending_keys));
        Some(text)
    }

    pub fn clear(&mut self) {
        self.pending_keys.clear();
        self.pending_count = None;
        self.started_at = None;
    }

    pub fn reconcile(&mut self, ctx: &KeyContext) {
        if self.last_context != Some(*ctx) {
            self.clear();
            self.last_context = Some(*ctx);
        }
    }

    pub fn flush_timeout(&mut self, ctx: &KeyContext) -> TimeoutResolution {
        let Some(deadline) = self.deadline() else {
            return TimeoutResolution::NotDue;
        };
        if Instant::now() < deadline {
            return TimeoutResolution::NotDue;
        }
        match self.flush_pending(ctx) {
            Some(cmd) => TimeoutResolution::Dispatch(cmd),
            None => TimeoutResolution::Cleared,
        }
    }

    pub fn handle_key(&mut self, event: KeyEvent, ctx: &KeyContext) -> KeyResolution {
        self.reconcile(ctx);
        if ctx.surface == SurfaceMode::Links {
            if event.kind != crossterm::event::KeyEventKind::Press {
                return KeyResolution::Ignored;
            }
            return KeyResolution::Hint(match event.code {
                KeyCode::Char(c) if event.modifiers.is_empty() => Some(c),
                _ => None,
            });
        }
        let Some(key) = normalize_key_event(event) else {
            return KeyResolution::Unbound(event);
        };

        if self.has_pending() && key == ShortcutKey::key(KeyCode::Esc) {
            self.clear();
            return KeyResolution::Cleared;
        }

        self.resolve_single_or_sequence(event, key, ctx, true)
    }

    fn resolve_single_or_sequence(
        &mut self,
        event: KeyEvent,
        key: ShortcutKey,
        ctx: &KeyContext,
        allow_retry_on_miss: bool,
    ) -> KeyResolution {
        // Numeric count prefix in Normal scope (e.g. `42G`)
        if self.pending_keys.is_empty()
            && self.keymap.has_numeric_goto_in(ctx)
            && let KeyCode::Char(ch) = key.code()
            && key.modifiers().is_empty()
            && ch.is_ascii_digit()
        {
            let digit = ch.to_digit(10).expect("ascii digit");
            if let Some(count) = self.pending_count {
                self.pending_count = Some(count.saturating_mul(10).saturating_add(digit));
                self.started_at = Some(Instant::now());
                return KeyResolution::Pending;
            } else if digit > 0 {
                // Only start a numeric prefix on 1..=9 unless '0' is unbound.
                let exact = self.keymap.match_exact(&[key], ctx);
                if exact.command.is_none() && !exact.has_longer_prefix {
                    self.pending_count = Some(digit);
                    self.started_at = Some(Instant::now());
                    return KeyResolution::Pending;
                }
            }
        }

        if let Some(count) = self.pending_count {
            if self.keymap.match_numeric_goto(key, ctx) {
                self.clear();
                return KeyResolution::Dispatch(BoundCommand::GotoPage(PageIndex::new(
                    count.saturating_sub(1) as usize,
                )));
            }
            self.clear();
            // Fall through to resolve the key normally without the aborted count.
        }

        self.pending_keys.push(key);
        let matched = self.keymap.match_exact(&self.pending_keys, ctx);
        match (matched.command, matched.has_longer_prefix) {
            (Some(cmd), false) => {
                self.clear();
                KeyResolution::Dispatch(cmd)
            }
            (_, true) => {
                self.started_at = Some(Instant::now());
                KeyResolution::Pending
            }
            (None, false) => {
                let had_prefix = self.pending_keys.len() > 1;
                self.clear();
                if allow_retry_on_miss && had_prefix {
                    // Retry the trailing key by itself (including numeric count) if a prefix missed.
                    return self.resolve_single_or_sequence(event, key, ctx, false);
                }
                KeyResolution::Unbound(event)
            }
        }
    }

    fn flush_pending(&mut self, ctx: &KeyContext) -> Option<BoundCommand> {
        if self.pending_keys.is_empty() {
            self.clear();
            return None;
        }
        let matched = self.keymap.match_exact(&self.pending_keys, ctx);
        self.clear();
        matched.command
    }
}

fn build_default_keymap() -> Keymap {
    let mut km = Keymap::empty();

    // Normal: surface open
    km.bind_exact(
        KeyScope::Normal,
        vec![ShortcutKey::char(':')],
        BoundCommand::OpenPalette {
            kind: PaletteKind::Command,
            options: PaletteOpenOptions::default(),
        },
    );
    km.bind_exact(
        KeyScope::Normal,
        vec![ShortcutKey::char('/')],
        BoundCommand::OpenSearch,
    );
    km.bind_exact(
        KeyScope::Normal,
        vec![ShortcutKey::char('?')],
        BoundCommand::OpenHelp,
    );

    km.bind_exact(
        KeyScope::Normal,
        vec![ShortcutKey::char('f')],
        BoundCommand::LinkHints,
    );
    // Normal: page navigation
    km.bind_exact(
        KeyScope::Normal,
        vec![ShortcutKey::char('j')],
        BoundCommand::NextPage,
    );
    km.bind_exact(
        KeyScope::Normal,
        vec![ShortcutKey::char('k')],
        BoundCommand::PrevPage,
    );
    km.bind_exact(
        KeyScope::Normal,
        vec![ShortcutKey::char('g'), ShortcutKey::char('g')],
        BoundCommand::FirstPage,
    );
    km.bind_exact(
        KeyScope::Normal,
        vec![ShortcutKey::char('G')],
        BoundCommand::LastPage,
    );
    km.bind_numeric_goto(KeyScope::Normal, ShortcutKey::char('G'));

    // Normal: view & pan
    for (ch, direction) in [
        ('H', PanDirection::Left),
        ('J', PanDirection::Down),
        ('K', PanDirection::Up),
        ('L', PanDirection::Right),
    ] {
        km.bind_exact(
            KeyScope::Normal,
            vec![ShortcutKey::char(ch)],
            BoundCommand::Pan {
                direction,
                amount: PanAmount::DefaultStep,
            },
        );
    }
    km.bind_exact(
        KeyScope::Normal,
        vec![ShortcutKey::char('+')],
        BoundCommand::ZoomIn,
    );
    km.bind_exact(
        KeyScope::Normal,
        vec![ShortcutKey::char('-')],
        BoundCommand::ZoomOut,
    );
    km.bind_exact(
        KeyScope::Normal,
        vec![ShortcutKey::char('=')],
        BoundCommand::ZoomReset,
    );

    // Normal: history
    km.bind_exact(
        KeyScope::Normal,
        vec![ShortcutKey::ctrl('o')],
        BoundCommand::HistoryBack,
    );
    km.bind_exact(
        KeyScope::Normal,
        vec![ShortcutKey::ctrl('i')],
        BoundCommand::HistoryForward,
    );

    // Normal: search
    km.bind_exact(
        KeyScope::NormalSearchActive,
        vec![ShortcutKey::char('n')],
        BoundCommand::NextSearchHit,
    );
    km.bind_exact(
        KeyScope::NormalSearchActive,
        vec![ShortcutKey::char('N')],
        BoundCommand::PrevSearchHit,
    );
    km.bind_exact(
        KeyScope::NormalSearchActive,
        vec![ShortcutKey::key(KeyCode::Esc)],
        BoundCommand::CancelSearch,
    );

    // Normal: quit
    km.bind_exact(
        KeyScope::Normal,
        vec![ShortcutKey::char('q')],
        BoundCommand::Quit,
    );

    // Palette control bindings (plain text editing goes directly to PaletteSession)
    km.bind_exact(
        KeyScope::Palette,
        vec![ShortcutKey::key(KeyCode::Esc)],
        BoundCommand::ClosePalette,
    );
    km.bind_exact(
        KeyScope::Palette,
        vec![ShortcutKey::key(KeyCode::Enter)],
        BoundCommand::PaletteSubmit,
    );
    km.bind_exact(
        KeyScope::Palette,
        vec![ShortcutKey::key(KeyCode::Tab)],
        BoundCommand::PaletteComplete,
    );
    km.bind_exact(
        KeyScope::Palette,
        vec![ShortcutKey::ctrl('p')],
        BoundCommand::PaletteSelectPrev,
    );
    km.bind_exact(
        KeyScope::Palette,
        vec![ShortcutKey::ctrl('n')],
        BoundCommand::PaletteSelectNext,
    );
    km.bind_exact(
        KeyScope::PaletteWithInputHistory,
        vec![ShortcutKey::key(KeyCode::Up)],
        BoundCommand::PaletteInputHistoryOlder,
    );
    km.bind_exact(
        KeyScope::PaletteWithInputHistory,
        vec![ShortcutKey::key(KeyCode::Down)],
        BoundCommand::PaletteInputHistoryNewer,
    );
    km.bind_exact(
        KeyScope::PaletteNoInputHistory,
        vec![ShortcutKey::key(KeyCode::Up)],
        BoundCommand::PaletteSelectPrev,
    );
    km.bind_exact(
        KeyScope::PaletteNoInputHistory,
        vec![ShortcutKey::key(KeyCode::Down)],
        BoundCommand::PaletteSelectNext,
    );

    // Help bindings
    km.bind_exact(
        KeyScope::Help,
        vec![ShortcutKey::key(KeyCode::Esc)],
        BoundCommand::CloseHelp,
    );
    km.bind_exact(
        KeyScope::Help,
        vec![ShortcutKey::char('j')],
        BoundCommand::HelpScrollDown,
    );
    km.bind_exact(
        KeyScope::Help,
        vec![ShortcutKey::key(KeyCode::Down)],
        BoundCommand::HelpScrollDown,
    );
    km.bind_exact(
        KeyScope::Help,
        vec![ShortcutKey::char('k')],
        BoundCommand::HelpScrollUp,
    );
    km.bind_exact(
        KeyScope::Help,
        vec![ShortcutKey::key(KeyCode::Up)],
        BoundCommand::HelpScrollUp,
    );

    km
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use crate::command::{BoundCommand, PaletteKind};
    use crate::viewport::PageIndex;

    use super::{
        KeyContext, KeyResolution, Keymap, KeymapPreset, SequenceResolver, ShortcutKey,
        SurfaceMode, format_shortcut_sequence, normalize_key_event, parse_key_sequence,
        parse_keymap_patch,
    };

    fn normal_ctx(search_active: bool) -> KeyContext {
        KeyContext {
            surface: SurfaceMode::Normal,
            search_active,
            palette_input_empty: true,
        }
    }

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn parse_and_format_key_sequences_round_trip_and_reject_invalid_syntax() {
        for spec in [
            "j", "gg", "<c-o>", "<m-x>", "<s-tab>", "<esc>", "<enter>", "<space>", "<f1>",
        ] {
            let parsed = parse_key_sequence(spec).expect(spec);
            assert_eq!(format_shortcut_sequence(&parsed), spec);
        }

        assert_eq!(
            parse_key_sequence("<comma>").expect("comma"),
            vec![ShortcutKey::char(',')]
        );
        assert_eq!(
            parse_key_sequence("<lt>").expect("lt"),
            vec![ShortcutKey::char('<')]
        );

        for invalid in [
            "",
            "<c-o",
            "<>",
            "<unknown-key>",
            "<win-j>",
            "<c-c-j>",
            "<f0>",
        ] {
            assert!(
                parse_key_sequence(invalid).is_err(),
                "expected error for {invalid:?}"
            );
        }
    }

    #[test]
    fn normalize_key_event_maps_meta_to_alt_lowercases_ctrl_and_drops_super() {
        let meta = normalize_key_event(key(KeyCode::Char('x'), KeyModifiers::META))
            .expect("meta should normalize to alt");
        assert_eq!(
            meta,
            ShortcutKey::new(KeyCode::Char('x'), KeyModifiers::ALT)
        );

        let ctrl_shift = normalize_key_event(key(
            KeyCode::Char('O'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ))
        .expect("ctrl+shift+O should normalize");
        assert_eq!(ctrl_shift, ShortcutKey::ctrl('o'));

        let shifted_char = normalize_key_event(key(KeyCode::Char('G'), KeyModifiers::SHIFT))
            .expect("shifted char should strip SHIFT");
        assert_eq!(shifted_char, ShortcutKey::char('G'));

        let backtab = normalize_key_event(key(KeyCode::BackTab, KeyModifiers::SHIFT))
            .expect("BackTab should strip SHIFT");
        assert_eq!(backtab, ShortcutKey::key(KeyCode::BackTab));

        assert_eq!(
            normalize_key_event(key(KeyCode::Char('a'), KeyModifiers::SUPER)),
            None
        );
        assert_eq!(
            normalize_key_event(key(KeyCode::Char('a'), KeyModifiers::HYPER)),
            None
        );
    }

    #[test]
    fn sequence_resolver_handles_prefixes_counts_escape_and_fallback() {
        let mut resolver = SequenceResolver::new(Keymap::default(), Duration::from_secs(1));
        let normal = normal_ctx(false);

        assert_eq!(
            resolver.handle_key(key(KeyCode::Char('g'), KeyModifiers::NONE), &normal),
            KeyResolution::Pending
        );
        assert_eq!(
            resolver.handle_key(key(KeyCode::Char('g'), KeyModifiers::NONE), &normal),
            KeyResolution::Dispatch(BoundCommand::FirstPage)
        );

        assert_eq!(
            resolver.handle_key(key(KeyCode::Char('0'), KeyModifiers::NONE), &normal),
            KeyResolution::Unbound(key(KeyCode::Char('0'), KeyModifiers::NONE))
        );
        assert_eq!(
            resolver.handle_key(key(KeyCode::Char('4'), KeyModifiers::NONE), &normal),
            KeyResolution::Pending
        );
        assert_eq!(
            resolver.handle_key(key(KeyCode::Char('2'), KeyModifiers::NONE), &normal),
            KeyResolution::Pending
        );
        assert_eq!(
            resolver.handle_key(key(KeyCode::Char('G'), KeyModifiers::SHIFT), &normal),
            KeyResolution::Dispatch(BoundCommand::GotoPage(PageIndex::new(41)))
        );

        assert_eq!(
            resolver.handle_key(key(KeyCode::Char('g'), KeyModifiers::NONE), &normal),
            KeyResolution::Pending
        );
        assert_eq!(
            resolver.handle_key(key(KeyCode::Esc, KeyModifiers::NONE), &normal),
            KeyResolution::Cleared
        );
        assert!(!resolver.has_pending());

        // Mismatched prefix `gj` retries trailing `j` on its own.
        assert_eq!(
            resolver.handle_key(key(KeyCode::Char('g'), KeyModifiers::NONE), &normal),
            KeyResolution::Pending
        );
        assert_eq!(
            resolver.handle_key(key(KeyCode::Char('j'), KeyModifiers::NONE), &normal),
            KeyResolution::Dispatch(BoundCommand::NextPage)
        );

        // Switching surface context clears pending state before resolving the next key.
        assert_eq!(
            resolver.handle_key(key(KeyCode::Char('g'), KeyModifiers::NONE), &normal),
            KeyResolution::Pending
        );
        let help = KeyContext {
            surface: SurfaceMode::Help,
            search_active: false,
            palette_input_empty: true,
        };
        assert_eq!(
            resolver.handle_key(key(KeyCode::Esc, KeyModifiers::NONE), &help),
            KeyResolution::Dispatch(BoundCommand::CloseHelp)
        );
    }

    #[test]
    fn keymap_scopes_and_patches_override_unbind_and_isolate_modes() {
        let mut km = Keymap::from_preset(KeymapPreset::Default);

        assert_eq!(
            km.match_exact(&[ShortcutKey::char('n')], &normal_ctx(false))
                .command,
            None
        );
        assert_eq!(
            km.match_exact(&[ShortcutKey::char('n')], &normal_ctx(true))
                .command,
            Some(BoundCommand::NextSearchHit)
        );

        let cmd_palette = KeyContext {
            surface: SurfaceMode::Palette(PaletteKind::Command),
            search_active: false,
            palette_input_empty: true,
        };
        let outline_palette = KeyContext {
            surface: SurfaceMode::Palette(PaletteKind::Outline),
            search_active: false,
            palette_input_empty: true,
        };
        assert_eq!(
            km.match_exact(&[ShortcutKey::key(KeyCode::Up)], &cmd_palette)
                .command,
            Some(BoundCommand::PaletteInputHistoryOlder)
        );
        assert_eq!(
            km.match_exact(&[ShortcutKey::key(KeyCode::Up)], &outline_palette)
                .command,
            Some(BoundCommand::PaletteSelectPrev)
        );

        let override_patch = parse_keymap_patch("normal", "j", Some("quit")).expect("valid patch");
        km.apply_patch(override_patch);
        assert_eq!(
            km.match_exact(&[ShortcutKey::char('j')], &normal_ctx(false))
                .command,
            Some(BoundCommand::Quit)
        );

        let unbind_patch = parse_keymap_patch("normal", "k", None).expect("valid unbind");
        km.apply_patch(unbind_patch);
        assert_eq!(
            km.match_exact(&[ShortcutKey::char('k')], &normal_ctx(false))
                .command,
            None
        );

        assert!(parse_keymap_patch("normal", "j", Some("help-scroll-down")).is_err());
        assert!(parse_keymap_patch("help", "j", Some("palette.submit")).is_err());
        assert!(
            parse_keymap_patch("normal.search-inactive", "n", Some("next-search-hit")).is_err()
        );
        assert!(
            parse_keymap_patch(
                "palette.outline",
                "<up>",
                Some("palette.input-history-older")
            )
            .is_err()
        );
    }

    #[test]
    fn timeout_flushes_ambiguous_prefix_binding() {
        let mut km = Keymap::empty();
        km.bind_exact(
            super::KeyScope::Normal,
            vec![ShortcutKey::char('g')],
            BoundCommand::NextPage,
        );
        km.bind_exact(
            super::KeyScope::Normal,
            vec![ShortcutKey::char('g'), ShortcutKey::char('g')],
            BoundCommand::FirstPage,
        );
        km.bind_exact(
            super::KeyScope::Normal,
            vec![ShortcutKey::char('z'), ShortcutKey::char('z')],
            BoundCommand::ZoomReset,
        );

        let mut resolver = SequenceResolver::new(km, Duration::ZERO);
        let normal = normal_ctx(false);
        assert_eq!(
            resolver.flush_timeout(&normal),
            super::TimeoutResolution::NotDue
        );
        assert_eq!(
            resolver.handle_key(key(KeyCode::Char('g'), KeyModifiers::NONE), &normal),
            KeyResolution::Pending
        );
        assert_eq!(
            resolver.flush_timeout(&normal),
            super::TimeoutResolution::Dispatch(BoundCommand::NextPage)
        );
        assert!(!resolver.has_pending());

        assert_eq!(
            resolver.handle_key(key(KeyCode::Char('z'), KeyModifiers::NONE), &normal),
            KeyResolution::Pending
        );
        assert_eq!(
            resolver.flush_timeout(&normal),
            super::TimeoutResolution::Cleared
        );
        assert!(!resolver.has_pending());
    }

    #[test]
    fn angle_keys_support_dash_and_shift_letters() {
        let ctrl_dash = parse_key_sequence("<c-->").expect("ctrl-dash should parse");
        assert_eq!(ctrl_dash, vec![ShortcutKey::ctrl('-')]);

        let shift_g = parse_key_sequence("<S-g>").expect("shift-letter should normalize case");
        assert_eq!(shift_g, vec![ShortcutKey::char('G')]);

        let ctrl_shift_g = parse_key_sequence("<C-S-g>").expect("ctrl-shift-letter should parse");
        assert_eq!(ctrl_shift_g, vec![ShortcutKey::ctrl('g')]);

        assert!(parse_key_sequence("<S-1>").is_err());
        assert!(parse_key_sequence("<c->").is_err());
    }

    #[test]
    fn missed_sequence_prefix_retries_trailing_numeric_count() {
        let km = Keymap::default();
        let mut resolver = SequenceResolver::new(km, Duration::from_secs(1));
        let normal = normal_ctx(false);

        assert_eq!(
            resolver.handle_key(key(KeyCode::Char('g'), KeyModifiers::NONE), &normal),
            KeyResolution::Pending
        );
        assert_eq!(
            resolver.handle_key(key(KeyCode::Char('2'), KeyModifiers::NONE), &normal),
            KeyResolution::Pending
        );
        assert_eq!(
            resolver.handle_key(key(KeyCode::Char('G'), KeyModifiers::SHIFT), &normal),
            KeyResolution::Dispatch(BoundCommand::GotoPage(PageIndex::new(1)))
        );
    }
}
