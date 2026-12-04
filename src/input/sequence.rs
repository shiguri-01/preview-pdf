use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::command::Command;
use crate::condition::{BindingCondition, ConditionExpr, RuntimeConditionContext};
use crate::extension::ExtensionUiSnapshot;

use super::shortcut::{ShortcutKey, format_shortcut_key};

pub const DEFAULT_SEQUENCE_TIMEOUT: Duration = Duration::from_millis(1000);

#[derive(thiserror::Error, Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceRegistrationError {
    #[error("key sequence must not be empty")]
    EmptySequence,
    #[error("<esc> cannot be used inside multi-key bindings")]
    ReservedKeyInSequence,
    #[error("count key binding suffix must not be a digit")]
    InvalidNumericSuffix,
    #[error("shifted character bindings must use the resulting character")]
    ShiftCharBindingUnsupported,
}

#[derive(Debug, Clone, Copy)]
pub struct KeyBindingContext<'a> {
    pub runtime: RuntimeConditionContext<'a>,
}

impl<'a> KeyBindingContext<'a> {
    pub fn normal(extensions: &'a ExtensionUiSnapshot) -> Self {
        Self {
            runtime: RuntimeConditionContext::normal(extensions),
        }
    }
}

#[derive(Debug, Clone)]
enum SequenceBinding {
    Exact {
        enabled_when: BindingCondition,
        priority: BindingPriority,
        keys: Vec<ShortcutKey>,
        command: Command,
    },
    NumericPrefix {
        enabled_when: BindingCondition,
        priority: BindingPriority,
        suffix: ShortcutKey,
    },
    TextInput {
        enabled_when: BindingCondition,
        priority: BindingPriority,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct BindingPriority {
    score: u16,
    order: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExactSequenceBinding {
    pub enabled_when: ConditionExpr,
    pub keys: Vec<ShortcutKey>,
    pub command_id: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NumericSequenceBinding {
    pub enabled_when: ConditionExpr,
    pub suffix: ShortcutKey,
    pub command_id: &'static str,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SequenceRegistrySnapshot {
    pub exact_bindings: Vec<ExactSequenceBinding>,
    pub numeric_prefix_bindings: Vec<NumericSequenceBinding>,
    pub text_input_bindings: Vec<ConditionExpr>,
}

#[derive(Debug, Clone, Default)]
pub struct SequenceRegistry {
    bindings: Vec<SequenceBinding>,
    next_order: u64,
}

impl SequenceRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_exact(
        &mut self,
        enabled_when: ConditionExpr,
        keys: &[ShortcutKey],
        command: Command,
    ) -> Result<(), SequenceRegistrationError> {
        if keys.is_empty() {
            return Err(SequenceRegistrationError::EmptySequence);
        }
        if keys.len() > 1 && keys.iter().copied().any(is_reserved_sequence_key) {
            return Err(SequenceRegistrationError::ReservedKeyInSequence);
        }
        let keys = keys
            .iter()
            .copied()
            .map(canonicalize_binding_key)
            .collect::<Result<Vec<_>, _>>()?;

        let enabled_when = BindingCondition::new(enabled_when);
        let priority = self.next_priority(&enabled_when);

        self.bindings.retain(|binding| {
            !matches!(
                binding,
                SequenceBinding::Exact {
                    enabled_when: existing_enabled_when,
                    keys: existing,
                    ..
                } if existing_enabled_when == &enabled_when
                    && existing == &keys
            )
        });
        self.bindings.push(SequenceBinding::Exact {
            enabled_when,
            priority,
            keys,
            command,
        });
        Ok(())
    }

    pub fn register_numeric_prefix(
        &mut self,
        enabled_when: ConditionExpr,
        suffix: ShortcutKey,
    ) -> Result<(), SequenceRegistrationError> {
        let suffix = canonicalize_binding_key(suffix)?;
        if is_reserved_sequence_key(suffix) {
            return Err(SequenceRegistrationError::ReservedKeyInSequence);
        }
        if is_digit_key(suffix) {
            return Err(SequenceRegistrationError::InvalidNumericSuffix);
        }

        let enabled_when = BindingCondition::new(enabled_when);
        let priority = self.next_priority(&enabled_when);

        self.bindings.retain(|binding| {
            !matches!(
                binding,
                SequenceBinding::NumericPrefix {
                    enabled_when: existing_enabled_when,
                    suffix: existing,
                    ..
                } if existing_enabled_when == &enabled_when
                    && *existing == suffix
            )
        });
        self.bindings.push(SequenceBinding::NumericPrefix {
            enabled_when,
            priority,
            suffix,
        });
        Ok(())
    }

    pub fn register_text_input(&mut self, enabled_when: ConditionExpr) {
        let enabled_when = BindingCondition::new(enabled_when);
        let priority = self.next_priority(&enabled_when);

        self.bindings.retain(|binding| {
            !matches!(
                binding,
                SequenceBinding::TextInput {
                    enabled_when: existing_enabled_when,
                    ..
                } if existing_enabled_when == &enabled_when
            )
        });
        self.bindings.push(SequenceBinding::TextInput {
            enabled_when,
            priority,
        });
    }

    pub fn unregister_exact(
        &mut self,
        enabled_when: ConditionExpr,
        keys: &[ShortcutKey],
    ) -> Result<bool, SequenceRegistrationError> {
        if keys.is_empty() {
            return Err(SequenceRegistrationError::EmptySequence);
        }
        let keys = keys
            .iter()
            .copied()
            .map(canonicalize_binding_key)
            .collect::<Result<Vec<_>, _>>()?;
        let original_len = self.bindings.len();
        let enabled_when = BindingCondition::new(enabled_when);
        self.bindings.retain(|binding| {
            !matches!(
                binding,
                SequenceBinding::Exact {
                    enabled_when: existing_enabled_when,
                    keys: existing,
                    ..
                } if &enabled_when == existing_enabled_when
                    && existing == &keys
            )
        });
        Ok(self.bindings.len() != original_len)
    }

    pub fn unregister_numeric_prefix(
        &mut self,
        enabled_when: ConditionExpr,
        suffix: ShortcutKey,
    ) -> Result<bool, SequenceRegistrationError> {
        let suffix = canonicalize_binding_key(suffix)?;
        if is_digit_key(suffix) {
            return Err(SequenceRegistrationError::InvalidNumericSuffix);
        }
        let original_len = self.bindings.len();
        let enabled_when = BindingCondition::new(enabled_when);
        self.bindings.retain(|binding| {
            !matches!(
                binding,
                SequenceBinding::NumericPrefix {
                    enabled_when: existing_enabled_when,
                    suffix: existing,
                    ..
                } if &enabled_when == existing_enabled_when
                    && *existing == suffix
            )
        });
        Ok(self.bindings.len() != original_len)
    }

    pub fn snapshot(&self) -> SequenceRegistrySnapshot {
        let mut snapshot = SequenceRegistrySnapshot::default();
        for binding in &self.bindings {
            match binding {
                SequenceBinding::Exact {
                    enabled_when,
                    keys,
                    command,
                    ..
                } => {
                    snapshot.exact_bindings.push(ExactSequenceBinding {
                        enabled_when: enabled_when.original(),
                        keys: keys.clone(),
                        command_id: command.id(),
                    });
                }
                SequenceBinding::NumericPrefix {
                    enabled_when,
                    suffix,
                    ..
                } => snapshot
                    .numeric_prefix_bindings
                    .push(NumericSequenceBinding {
                        enabled_when: enabled_when.original(),
                        suffix: *suffix,
                        command_id: "goto-page",
                    }),
                SequenceBinding::TextInput { enabled_when, .. } => {
                    snapshot.text_input_bindings.push(enabled_when.original())
                }
            }
        }
        snapshot
    }

    fn next_priority(&mut self, enabled_when: &BindingCondition) -> BindingPriority {
        let order = self.next_order;
        self.next_order = self.next_order.saturating_add(1);
        BindingPriority {
            score: enabled_when.priority_score(),
            order,
        }
    }

    fn match_buffer(&self, buffer: &[ShortcutKey], ctx: KeyBindingContext<'_>) -> RegistryMatch {
        let mut exact = None;
        let mut text_input = None;
        let mut has_prefix = false;

        for binding in &self.bindings {
            if !binding_matches_context(binding, ctx) {
                continue;
            }

            match binding {
                SequenceBinding::Exact {
                    priority,
                    keys,
                    command,
                    ..
                } => {
                    if keys.as_slice() == buffer {
                        exact = select_higher_priority_command(
                            exact,
                            CommandMatch {
                                priority: *priority,
                                command: command.clone(),
                            },
                        );
                    } else if keys.starts_with(buffer) {
                        has_prefix = true;
                    }
                }
                SequenceBinding::NumericPrefix {
                    priority, suffix, ..
                } => match match_numeric_prefix(buffer, *suffix) {
                    NumericMatch::None => {}
                    NumericMatch::Prefix => has_prefix = true,
                    NumericMatch::Exact(command) => {
                        exact = select_higher_priority_command(
                            exact,
                            CommandMatch {
                                priority: *priority,
                                command,
                            },
                        );
                    }
                },
                SequenceBinding::TextInput { priority, .. } => {
                    if buffer.len() == 1
                        && let Some(command) = text_input_command_for_key(buffer[0])
                    {
                        text_input = select_higher_priority_command(
                            text_input,
                            CommandMatch {
                                priority: *priority,
                                command,
                            },
                        );
                    }
                }
            }
        }

        RegistryMatch {
            exact: exact.or(text_input).map(|matched| matched.command),
            has_prefix,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SequenceResolution {
    Noop,
    Pending,
    Cleared,
    Dispatch(Command),
    DispatchWithRedraw(Command),
    // When a pending sequence is committed before processing the latest key, the
    // old command must be emitted first and the new key must still be processed.
    DispatchThen {
        first: Command,
        next: Box<SequenceResolution>,
        redraw: bool,
    },
}

#[derive(Debug, Clone)]
struct SequenceState {
    buffer: Vec<ShortcutKey>,
    last_update: Option<Instant>,
    timeout: Duration,
}

impl SequenceState {
    fn new(timeout: Duration) -> Self {
        Self {
            buffer: Vec::new(),
            last_update: None,
            timeout,
        }
    }

    fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }

    fn as_slice(&self) -> &[ShortcutKey] {
        &self.buffer
    }

    fn push(&mut self, key: ShortcutKey) {
        self.buffer.push(key);
        self.last_update = Some(Instant::now());
    }

    fn clear(&mut self) -> bool {
        let had_buffer = !self.buffer.is_empty();
        self.buffer.clear();
        self.last_update = None;
        had_buffer
    }

    fn is_timed_out(&self) -> bool {
        self.last_update
            .is_some_and(|last_update| last_update.elapsed() >= self.timeout)
    }
}

#[derive(Clone)]
pub struct SequenceResolver {
    registry: SequenceRegistry,
    state: SequenceState,
}

impl SequenceResolver {
    pub fn new(registry: SequenceRegistry, timeout: Duration) -> Self {
        Self {
            registry,
            state: SequenceState::new(timeout),
        }
    }

    pub fn handle_key_in_context(
        &mut self,
        ctx: KeyBindingContext<'_>,
        key: KeyEvent,
    ) -> SequenceResolution {
        match normalize_key(key) {
            Some(key) => self.handle_normalized_key(ctx, key),
            None if self.state.is_empty() => SequenceResolution::Noop,
            None if self.state.is_timed_out() => self.confirm_pending(ctx),
            None => {
                self.state.clear();
                SequenceResolution::Cleared
            }
        }
    }

    fn handle_normalized_key(
        &mut self,
        ctx: KeyBindingContext<'_>,
        key: ShortcutKey,
    ) -> SequenceResolution {
        let pending_exact = self
            .match_pending_buffer(ctx)
            .and_then(|matched| matched.exact);
        let had_pending = !self.state.is_empty();

        if had_pending {
            if self.state.is_timed_out() {
                // Timeout is checked again on the next key so a sequence still commits even
                // if no wake event arrived before the user continued typing.
                return match self.confirm_pending(ctx) {
                    SequenceResolution::Dispatch(command) => {
                        if command_stops_followup_reprocessing(&command) {
                            SequenceResolution::Dispatch(command)
                        } else {
                            SequenceResolution::DispatchThen {
                                first: command,
                                next: Box::new(self.handle_normalized_key(ctx, key)),
                                redraw: true,
                            }
                        }
                    }
                    SequenceResolution::Cleared | SequenceResolution::Noop => {
                        self.handle_normalized_key(ctx, key)
                    }
                    SequenceResolution::Pending
                    | SequenceResolution::DispatchWithRedraw(_)
                    | SequenceResolution::DispatchThen { .. } => {
                        unreachable!(
                            "confirming a timed out sequence cannot return a derived resolution"
                        )
                    }
                };
            }

            if key.code() == KeyCode::Esc {
                self.state.clear();
                return SequenceResolution::Cleared;
            }
        }

        self.state.push(key);
        self.resolve_pending_after_input(ctx, key, pending_exact)
    }

    pub fn flush_timeout(&mut self, ctx: KeyBindingContext<'_>) -> SequenceResolution {
        if self.state.is_empty() || !self.state.is_timed_out() {
            return SequenceResolution::Noop;
        }

        let command = self.registry.match_buffer(self.state.as_slice(), ctx).exact;
        match command {
            Some(command) => {
                self.state.clear();
                SequenceResolution::Dispatch(command)
            }
            None => {
                self.state.clear();
                SequenceResolution::Cleared
            }
        }
    }

    pub fn clear(&mut self) -> bool {
        self.state.clear()
    }

    pub fn reconcile(&mut self, ctx: KeyBindingContext<'_>) -> bool {
        if self.state.is_empty() {
            return false;
        }
        let matched = self.registry.match_buffer(self.state.as_slice(), ctx);
        if matched.exact.is_some() || matched.has_prefix {
            return false;
        }
        self.state.clear()
    }

    pub fn snapshot(&self) -> SequenceRegistrySnapshot {
        self.registry.snapshot()
    }

    pub fn timeout(&self) -> Duration {
        self.state.timeout
    }

    pub fn pending_display(&self) -> Option<String> {
        (!self.state.is_empty()).then(|| format_pending_buffer(self.state.as_slice()))
    }

    pub fn has_pending(&self) -> bool {
        !self.state.is_empty()
    }

    fn confirm_pending(&mut self, ctx: KeyBindingContext<'_>) -> SequenceResolution {
        let command = self.registry.match_buffer(self.state.as_slice(), ctx).exact;
        match command {
            Some(command) => {
                self.state.clear();
                SequenceResolution::Dispatch(command)
            }
            None => {
                self.state.clear();
                SequenceResolution::Cleared
            }
        }
    }

    fn resolve_pending_after_input(
        &mut self,
        ctx: KeyBindingContext<'_>,
        latest_key: ShortcutKey,
        pending_exact: Option<Command>,
    ) -> SequenceResolution {
        let Some(matched) = self.match_pending_buffer(ctx) else {
            self.state.clear();
            return SequenceResolution::Cleared;
        };
        match (matched.exact, matched.has_prefix) {
            (Some(command), false) => {
                self.state.clear();
                SequenceResolution::Dispatch(command)
            }
            (Some(_), true) | (None, true) => SequenceResolution::Pending,
            (None, false) => {
                let had_pending = self.state.as_slice().len() > 1;
                self.state.clear();
                if !had_pending {
                    return SequenceResolution::Noop;
                }

                if let Some(command) = pending_exact {
                    if command_stops_followup_reprocessing(&command) {
                        return SequenceResolution::Dispatch(command);
                    }

                    SequenceResolution::DispatchThen {
                        first: command,
                        next: Box::new(self.handle_normalized_key(ctx, latest_key)),
                        redraw: true,
                    }
                } else {
                    match self.handle_normalized_key(ctx, latest_key) {
                        SequenceResolution::Noop => SequenceResolution::Cleared,
                        SequenceResolution::Dispatch(command) => {
                            SequenceResolution::DispatchWithRedraw(command)
                        }
                        next => next,
                    }
                }
            }
        }
    }

    fn match_pending_buffer(&self, ctx: KeyBindingContext<'_>) -> Option<RegistryMatch> {
        (!self.state.is_empty()).then(|| self.registry.match_buffer(self.state.as_slice(), ctx))
    }
}

fn command_stops_followup_reprocessing(command: &Command) -> bool {
    matches!(
        command,
        Command::OpenHelp
            | Command::CloseHelp
            | Command::OpenPalette { .. }
            | Command::ClosePalette
            | Command::OpenSearch
            | Command::OpenSearchResults
            | Command::OpenHistory
            | Command::OpenOutline
    )
}

fn binding_matches_context(binding: &SequenceBinding, ctx: KeyBindingContext<'_>) -> bool {
    let enabled_when = match binding {
        SequenceBinding::Exact { enabled_when, .. }
        | SequenceBinding::NumericPrefix { enabled_when, .. }
        | SequenceBinding::TextInput { enabled_when, .. } => enabled_when,
    };

    enabled_when.is_met(&ctx.runtime)
}

fn text_input_command_for_key(key: ShortcutKey) -> Option<Command> {
    let modifiers = key.modifiers();
    if !(modifiers.is_empty() || modifiers == KeyModifiers::CONTROL | KeyModifiers::ALT) {
        return None;
    }

    match key.code() {
        KeyCode::Char(ch) => Some(Command::TextInsert {
            text: ch.to_string(),
        }),
        _ => None,
    }
}

#[derive(Debug, Clone)]
struct RegistryMatch {
    exact: Option<Command>,
    has_prefix: bool,
}

#[derive(Debug, Clone)]
struct CommandMatch {
    priority: BindingPriority,
    command: Command,
}

fn select_higher_priority_command(
    current: Option<CommandMatch>,
    candidate: CommandMatch,
) -> Option<CommandMatch> {
    match current {
        Some(current) if current.priority > candidate.priority => Some(current),
        _ => Some(candidate),
    }
}

enum NumericMatch {
    None,
    Prefix,
    Exact(Command),
}

fn match_numeric_prefix(buffer: &[ShortcutKey], suffix: ShortcutKey) -> NumericMatch {
    let mut digits = String::new();
    let mut index = 0;

    while let Some(key) = buffer.get(index) {
        if let KeyCode::Char(ch) = key.code()
            && key.modifiers() == KeyModifiers::NONE
            && ch.is_ascii_digit()
        {
            digits.push(ch);
            index += 1;
            continue;
        }
        break;
    }

    if digits.is_empty() {
        return NumericMatch::None;
    }

    if index == buffer.len() {
        return NumericMatch::Prefix;
    }

    if index + 1 != buffer.len() || buffer[index] != suffix {
        return NumericMatch::None;
    }

    match digits.parse::<usize>() {
        Ok(page) => NumericMatch::Exact(Command::GotoPage { page }),
        Err(_) => NumericMatch::None,
    }
}

fn normalize_key(key: KeyEvent) -> Option<ShortcutKey> {
    ShortcutKey::try_new(key.code, canonicalize_runtime_modifiers(key.modifiers))
        .ok()
        .map(normalize_shortcut_key)
}

fn canonicalize_runtime_modifiers(mut modifiers: KeyModifiers) -> KeyModifiers {
    if modifiers.contains(KeyModifiers::META) {
        modifiers.remove(KeyModifiers::META);
        modifiers.insert(KeyModifiers::ALT);
    }
    modifiers
}

fn canonicalize_binding_key(key: ShortcutKey) -> Result<ShortcutKey, SequenceRegistrationError> {
    if matches!(key.code(), KeyCode::Char(_))
        && key.modifiers().contains(KeyModifiers::SHIFT)
        && !key
            .modifiers()
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        return Err(SequenceRegistrationError::ShiftCharBindingUnsupported);
    }

    Ok(normalize_shortcut_key(key))
}

fn normalize_shortcut_key(key: ShortcutKey) -> ShortcutKey {
    match key.code() {
        KeyCode::Char(ch) => {
            let mut modifiers = key.modifiers();
            if modifiers.intersects(KeyModifiers::SHIFT | KeyModifiers::CONTROL | KeyModifiers::ALT)
            {
                modifiers.remove(KeyModifiers::SHIFT);
            }

            let normalized_char = if modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                && ch.is_ascii_alphabetic()
            {
                ch.to_ascii_lowercase()
            } else {
                ch
            };

            ShortcutKey::new(KeyCode::Char(normalized_char), modifiers)
        }
        _ => ShortcutKey::new(key.code(), key.modifiers()),
    }
}

fn is_reserved_sequence_key(key: ShortcutKey) -> bool {
    matches!(key.code(), KeyCode::Esc)
}

fn is_digit_key(key: ShortcutKey) -> bool {
    matches!(key.code(), KeyCode::Char(ch) if key.modifiers() == KeyModifiers::NONE && ch.is_ascii_digit())
}

fn format_pending_buffer(buffer: &[ShortcutKey]) -> String {
    let mut formatted = String::new();
    let mut previous_was_plain_char = false;

    for key in buffer {
        let (part, is_plain_char) = match key.code() {
            KeyCode::Char(ch) if key.modifiers() == KeyModifiers::NONE => (ch.to_string(), true),
            _ => (format_shortcut_key(*key), false),
        };

        if !(formatted.is_empty() || previous_was_plain_char && is_plain_char) {
            formatted.push(' ');
        }
        formatted.push_str(&part);
        previous_was_plain_char = is_plain_char;
    }
    formatted
}

#[cfg(test)]
mod tests {
    use super::{
        DEFAULT_SEQUENCE_TIMEOUT, KeyBindingContext, SequenceRegistrationError, SequenceRegistry,
        SequenceResolution, SequenceResolver,
    };
    use crate::app::Mode;
    use crate::command::Command;
    use crate::condition::{ConditionExpr, RuntimeCondition, RuntimeConditionContext};
    use crate::extension::ExtensionUiSnapshot;
    use crate::input::shortcut::ShortcutKey;
    use crate::palette::PaletteKind;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::Duration;

    fn handle_normal_key(resolver: &mut SequenceResolver, key: KeyEvent) -> SequenceResolution {
        let extensions = ExtensionUiSnapshot::default();
        resolver.handle_key_in_context(KeyBindingContext::normal(&extensions), key)
    }

    fn extension_snapshot(search_active: bool) -> ExtensionUiSnapshot {
        ExtensionUiSnapshot {
            search: crate::search::SearchUiSnapshot {
                active: search_active,
                ..Default::default()
            },
            ..ExtensionUiSnapshot::default()
        }
    }

    #[test]
    fn exact_single_key_dispatches_immediately() {
        let mut registry = SequenceRegistry::new();
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('j')],
                Command::NextPage,
            )
            .expect("single-key binding should register");
        let mut resolver = SequenceResolver::new(registry, DEFAULT_SEQUENCE_TIMEOUT);

        let resolution = handle_normal_key(
            &mut resolver,
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        );

        assert_eq!(resolution, SequenceResolution::Dispatch(Command::NextPage));
        assert_eq!(resolver.pending_display(), None);
    }

    #[test]
    fn ambiguous_exact_waits_for_timeout() {
        let mut registry = SequenceRegistry::new();
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('g')],
                Command::FirstPage,
            )
            .expect("single-key binding should register");
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('g'), ShortcutKey::char('g')],
                Command::LastPage,
            )
            .expect("multi-key binding should register");
        let mut resolver = SequenceResolver::new(registry, Duration::ZERO);

        let first = handle_normal_key(
            &mut resolver,
            KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
        );
        assert_eq!(first, SequenceResolution::Pending);
        assert_eq!(resolver.pending_display().as_deref(), Some("g"));

        let timeout = resolver.flush_timeout(normal_context(&ExtensionUiSnapshot::default()));
        assert_eq!(timeout, SequenceResolution::Dispatch(Command::FirstPage));
        assert_eq!(resolver.pending_display(), None);
    }

    #[test]
    fn conditional_bindings_resolve_only_when_enabled() {
        static PALETTE_MODE: &[RuntimeCondition] = &[RuntimeCondition::ModeIs(Mode::Palette)];

        let mut registry = SequenceRegistry::new();
        registry
            .register_exact(
                ConditionExpr::All(PALETTE_MODE),
                &[ShortcutKey::key(KeyCode::Enter)],
                Command::PaletteSubmit,
            )
            .expect("palette binding should register");
        let mut resolver = SequenceResolver::new(registry, DEFAULT_SEQUENCE_TIMEOUT);
        let extensions = ExtensionUiSnapshot::default();

        assert_eq!(
            handle_normal_key(
                &mut resolver,
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
            ),
            SequenceResolution::Noop
        );
        assert_eq!(
            resolver.handle_key_in_context(
                palette_context(&extensions),
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            ),
            SequenceResolution::Dispatch(Command::PaletteSubmit)
        );
    }

    #[test]
    fn more_specific_binding_wins_over_later_broad_binding() {
        static PALETTE_MODE: &[RuntimeCondition] = &[RuntimeCondition::ModeIs(Mode::Palette)];
        static COMMAND_PALETTE: &[RuntimeCondition] =
            &[RuntimeCondition::PaletteKindIs(PaletteKind::Command)];

        let mut registry = SequenceRegistry::new();
        registry
            .register_exact(
                ConditionExpr::All(COMMAND_PALETTE),
                &[ShortcutKey::key(KeyCode::Enter)],
                Command::PaletteSubmit,
            )
            .expect("specific binding should register");
        registry
            .register_exact(
                ConditionExpr::All(PALETTE_MODE),
                &[ShortcutKey::key(KeyCode::Enter)],
                Command::ClosePalette,
            )
            .expect("broad binding should register");
        let mut resolver = SequenceResolver::new(registry, DEFAULT_SEQUENCE_TIMEOUT);
        let extensions = ExtensionUiSnapshot::default();

        assert_eq!(
            resolver.handle_key_in_context(
                palette_context(&extensions),
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            ),
            SequenceResolution::Dispatch(Command::PaletteSubmit)
        );
    }

    #[test]
    fn equal_priority_bindings_use_later_registration() {
        static SEARCH_ACTIVE: &[RuntimeCondition] = &[RuntimeCondition::SearchIsActive];
        static NORMAL_MODE: &[RuntimeCondition] = &[RuntimeCondition::ModeIs(Mode::Normal)];

        let mut registry = SequenceRegistry::new();
        registry
            .register_exact(
                ConditionExpr::All(SEARCH_ACTIVE),
                &[ShortcutKey::char('x')],
                Command::NextPage,
            )
            .expect("first binding should register");
        registry
            .register_exact(
                ConditionExpr::All(NORMAL_MODE),
                &[ShortcutKey::char('x')],
                Command::PrevPage,
            )
            .expect("later binding should register");
        let mut resolver = SequenceResolver::new(registry, DEFAULT_SEQUENCE_TIMEOUT);
        let extensions = extension_snapshot(true);

        assert_eq!(
            resolver.handle_key_in_context(
                normal_context(&extensions),
                KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
            ),
            SequenceResolution::Dispatch(Command::PrevPage)
        );
    }

    #[test]
    fn text_input_binding_accepts_plain_and_ctrl_alt_chars_only() {
        let mut registry = SequenceRegistry::new();
        registry.register_text_input(ConditionExpr::Always);
        let mut resolver = SequenceResolver::new(registry, DEFAULT_SEQUENCE_TIMEOUT);
        let extensions = ExtensionUiSnapshot::default();

        let cases = [
            (
                KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
                SequenceResolution::Dispatch(Command::TextInsert {
                    text: "x".to_string(),
                }),
            ),
            (
                KeyEvent::new(
                    KeyCode::Char('@'),
                    KeyModifiers::CONTROL | KeyModifiers::ALT,
                ),
                SequenceResolution::Dispatch(Command::TextInsert {
                    text: "@".to_string(),
                }),
            ),
            (
                KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
                SequenceResolution::Noop,
            ),
            (
                KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT),
                SequenceResolution::Noop,
            ),
        ];

        for (key, expected) in cases {
            assert_eq!(
                resolver.handle_key_in_context(palette_context(&extensions), key),
                expected,
                "unexpected text input resolution for {key:?}",
            );
        }
    }

    #[test]
    fn exact_binding_takes_precedence_over_text_input() {
        let extensions = ExtensionUiSnapshot::default();

        let mut same_priority = SequenceRegistry::new();
        same_priority
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::new(
                    KeyCode::Char('@'),
                    KeyModifiers::CONTROL | KeyModifiers::ALT,
                )],
                Command::TextYank,
            )
            .expect("exact binding should register");
        same_priority.register_text_input(ConditionExpr::Always);
        let mut resolver = SequenceResolver::new(same_priority, DEFAULT_SEQUENCE_TIMEOUT);
        assert_eq!(
            resolver.handle_key_in_context(
                palette_context(&extensions),
                KeyEvent::new(
                    KeyCode::Char('@'),
                    KeyModifiers::CONTROL | KeyModifiers::ALT
                ),
            ),
            SequenceResolution::Dispatch(Command::TextYank)
        );

        static PALETTE_MODE: &[RuntimeCondition] = &[RuntimeCondition::ModeIs(Mode::Palette)];
        static COMMAND_PALETTE: &[RuntimeCondition] =
            &[RuntimeCondition::PaletteKindIs(PaletteKind::Command)];

        let mut lower_priority_exact = SequenceRegistry::new();
        lower_priority_exact.register_text_input(ConditionExpr::All(COMMAND_PALETTE));
        lower_priority_exact
            .register_exact(
                ConditionExpr::All(PALETTE_MODE),
                &[ShortcutKey::char('x')],
                Command::ClosePalette,
            )
            .expect("exact binding should register");
        let mut resolver = SequenceResolver::new(lower_priority_exact, DEFAULT_SEQUENCE_TIMEOUT);
        assert_eq!(
            resolver.handle_key_in_context(
                palette_context(&extensions),
                KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
            ),
            SequenceResolution::Dispatch(Command::ClosePalette)
        );
    }

    fn palette_context<'a>(extensions: &'a ExtensionUiSnapshot) -> KeyBindingContext<'a> {
        KeyBindingContext {
            runtime: RuntimeConditionContext::new(
                Mode::Palette,
                Some(PaletteKind::Command),
                extensions,
            ),
        }
    }

    fn normal_context<'a>(extensions: &'a ExtensionUiSnapshot) -> KeyBindingContext<'a> {
        KeyBindingContext {
            runtime: RuntimeConditionContext::normal(extensions),
        }
    }

    #[test]
    fn expired_pending_sequence_dispatches_before_consuming_next_key() {
        let mut registry = SequenceRegistry::new();
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('g')],
                Command::FirstPage,
            )
            .expect("single-key binding should register");
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('g'), ShortcutKey::char('g')],
                Command::LastPage,
            )
            .expect("multi-key binding should register");
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('j')],
                Command::NextPage,
            )
            .expect("single-key binding should register");
        let mut resolver = SequenceResolver::new(registry, Duration::ZERO);

        assert_eq!(
            handle_normal_key(
                &mut resolver,
                KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE)
            ),
            SequenceResolution::Pending
        );

        let resolution = handle_normal_key(
            &mut resolver,
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        );
        assert_eq!(
            resolution,
            SequenceResolution::DispatchThen {
                first: Command::FirstPage,
                next: Box::new(SequenceResolution::Dispatch(Command::NextPage)),
                redraw: true,
            }
        );
    }

    #[test]
    fn expired_pending_mode_change_does_not_reprocess_next_key() {
        let mut registry = SequenceRegistry::new();
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('g')],
                Command::OpenHelp,
            )
            .expect("single-key binding should register");
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('g'), ShortcutKey::char('g')],
                Command::LastPage,
            )
            .expect("multi-key binding should register");
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('j')],
                Command::NextPage,
            )
            .expect("single-key binding should register");
        let mut resolver = SequenceResolver::new(registry, Duration::ZERO);

        assert_eq!(
            handle_normal_key(
                &mut resolver,
                KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE)
            ),
            SequenceResolution::Pending
        );

        let resolution = handle_normal_key(
            &mut resolver,
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        );
        assert_eq!(resolution, SequenceResolution::Dispatch(Command::OpenHelp));
    }

    #[test]
    fn pending_sequence_reevaluates_runtime_context_on_flush_timeout_and_continuation() {
        static SEARCH_ACTIVE: &[RuntimeCondition] = &[RuntimeCondition::SearchIsActive];
        let active_extensions = extension_snapshot(true);
        let inactive_extensions = ExtensionUiSnapshot::default();

        // Timeout flush clears a pending exact match whose condition became false.
        let mut flush_registry = SequenceRegistry::new();
        flush_registry
            .register_exact(
                ConditionExpr::All(SEARCH_ACTIVE),
                &[ShortcutKey::char('g')],
                Command::FirstPage,
            )
            .expect("conditional binding should register");
        flush_registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('g'), ShortcutKey::char('g')],
                Command::LastPage,
            )
            .expect("multi-key binding should register");
        flush_registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('x')],
                Command::NextPage,
            )
            .expect("single-key binding should register");

        let mut flush_resolver = SequenceResolver::new(flush_registry.clone(), Duration::ZERO);
        assert_eq!(
            flush_resolver.handle_key_in_context(
                normal_context(&active_extensions),
                KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
            ),
            SequenceResolution::Pending
        );
        assert_eq!(
            flush_resolver.flush_timeout(normal_context(&inactive_extensions)),
            SequenceResolution::Cleared
        );

        // Next-key timeout confirmation skips the now-disabled pending command and runs the new key.
        let mut timeout_key_resolver = SequenceResolver::new(flush_registry, Duration::ZERO);
        assert_eq!(
            timeout_key_resolver.handle_key_in_context(
                normal_context(&active_extensions),
                KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
            ),
            SequenceResolution::Pending
        );
        assert_eq!(
            timeout_key_resolver.handle_key_in_context(
                normal_context(&inactive_extensions),
                KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
            ),
            SequenceResolution::Dispatch(Command::NextPage)
        );

        // Continuing a multi-key sequence clears it when its condition is no longer met.
        let mut continuation_registry = SequenceRegistry::new();
        continuation_registry
            .register_exact(
                ConditionExpr::All(SEARCH_ACTIVE),
                &[ShortcutKey::char('g'), ShortcutKey::char('g')],
                Command::FirstPage,
            )
            .expect("conditional binding should register");
        let mut continuation_resolver =
            SequenceResolver::new(continuation_registry, DEFAULT_SEQUENCE_TIMEOUT);
        assert_eq!(
            continuation_resolver.handle_key_in_context(
                normal_context(&active_extensions),
                KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
            ),
            SequenceResolution::Pending
        );
        assert_eq!(
            continuation_resolver.handle_key_in_context(
                normal_context(&inactive_extensions),
                KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
            ),
            SequenceResolution::Cleared
        );
    }

    #[test]
    fn reconcile_clears_pending_sequence_disabled_by_current_context() {
        static NORMAL_MODE: &[RuntimeCondition] = &[RuntimeCondition::ModeIs(Mode::Normal)];

        let mut registry = SequenceRegistry::new();
        registry
            .register_exact(
                ConditionExpr::All(NORMAL_MODE),
                &[ShortcutKey::char('g'), ShortcutKey::char('g')],
                Command::FirstPage,
            )
            .expect("conditional binding should register");
        let mut resolver = SequenceResolver::new(registry, DEFAULT_SEQUENCE_TIMEOUT);
        let extensions = ExtensionUiSnapshot::default();

        assert_eq!(
            resolver.handle_key_in_context(
                normal_context(&extensions),
                KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
            ),
            SequenceResolution::Pending
        );
        assert!(resolver.reconcile(KeyBindingContext {
            runtime: RuntimeConditionContext::new(Mode::Help, None, &extensions),
        }));
        assert_eq!(resolver.pending_display(), None);
    }

    #[test]
    fn mismatch_after_pending_exact_match_reprocesses_latest_key() {
        let mut registry = SequenceRegistry::new();
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('g')],
                Command::FirstPage,
            )
            .expect("single-key binding should register");
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('g'), ShortcutKey::char('g')],
                Command::LastPage,
            )
            .expect("multi-key binding should register");
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('x')],
                Command::NextPage,
            )
            .expect("single-key binding should register");
        let mut resolver = SequenceResolver::new(registry, DEFAULT_SEQUENCE_TIMEOUT);

        assert_eq!(
            handle_normal_key(
                &mut resolver,
                KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE)
            ),
            SequenceResolution::Pending
        );

        let mismatch = handle_normal_key(
            &mut resolver,
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
        );
        assert_eq!(
            mismatch,
            SequenceResolution::DispatchThen {
                first: Command::FirstPage,
                next: Box::new(SequenceResolution::Dispatch(Command::NextPage)),
                redraw: true,
            }
        );
        assert_eq!(resolver.pending_display(), None);
    }

    #[test]
    fn mismatch_after_pending_prefix_reprocesses_or_clears() {
        let mut registry = SequenceRegistry::new();
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('g'), ShortcutKey::char('g')],
                Command::FirstPage,
            )
            .expect("multi-key binding should register");
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('x')],
                Command::NextPage,
            )
            .expect("single-key binding should register");
        let mut resolver = SequenceResolver::new(registry, DEFAULT_SEQUENCE_TIMEOUT);

        assert_eq!(
            handle_normal_key(
                &mut resolver,
                KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE)
            ),
            SequenceResolution::Pending
        );
        assert_eq!(
            handle_normal_key(
                &mut resolver,
                KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
            ),
            SequenceResolution::DispatchWithRedraw(Command::NextPage)
        );
        assert_eq!(resolver.pending_display(), None);

        assert_eq!(
            handle_normal_key(
                &mut resolver,
                KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE)
            ),
            SequenceResolution::Pending
        );
        assert_eq!(
            handle_normal_key(
                &mut resolver,
                KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE),
            ),
            SequenceResolution::Cleared
        );
        assert_eq!(resolver.pending_display(), None);
    }

    #[test]
    fn numeric_prefix_dispatches_and_formats_pending_digits() {
        let mut registry = SequenceRegistry::new();
        registry
            .register_numeric_prefix(ConditionExpr::Always, ShortcutKey::char('G'))
            .expect("numeric prefix binding should register");
        let mut resolver = SequenceResolver::new(registry, DEFAULT_SEQUENCE_TIMEOUT);

        assert_eq!(
            handle_normal_key(
                &mut resolver,
                KeyEvent::new(KeyCode::Char('4'), KeyModifiers::NONE)
            ),
            SequenceResolution::Pending
        );
        assert_eq!(
            handle_normal_key(
                &mut resolver,
                KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE)
            ),
            SequenceResolution::Pending
        );
        assert_eq!(resolver.pending_display().as_deref(), Some("42"));

        let dispatch = handle_normal_key(
            &mut resolver,
            KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE),
        );
        assert_eq!(
            dispatch,
            SequenceResolution::Dispatch(Command::GotoPage { page: 42 })
        );
    }

    #[test]
    fn unregister_removes_exact_and_numeric_prefix_bindings() {
        let mut registry = SequenceRegistry::new();
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('j')],
                Command::NextPage,
            )
            .expect("exact binding should register");
        registry
            .register_numeric_prefix(ConditionExpr::Always, ShortcutKey::char('G'))
            .expect("numeric prefix binding should register");

        assert!(
            registry
                .unregister_exact(ConditionExpr::Always, &[ShortcutKey::char('j')])
                .expect("exact binding should unregister")
        );
        assert!(
            registry
                .unregister_numeric_prefix(ConditionExpr::Always, ShortcutKey::char('G'))
                .expect("numeric prefix binding should unregister")
        );

        let mut resolver = SequenceResolver::new(registry, DEFAULT_SEQUENCE_TIMEOUT);
        assert_eq!(
            handle_normal_key(
                &mut resolver,
                KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)
            ),
            SequenceResolution::Noop
        );
        assert_eq!(
            handle_normal_key(
                &mut resolver,
                KeyEvent::new(KeyCode::Char('4'), KeyModifiers::NONE)
            ),
            SequenceResolution::Noop
        );
    }

    #[test]
    fn registry_rejects_invalid_bindings() {
        let mut registry = SequenceRegistry::new();

        assert_eq!(
            registry.register_exact(ConditionExpr::Always, &[], Command::FirstPage),
            Err(SequenceRegistrationError::EmptySequence)
        );
        assert_eq!(
            registry.register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('g'), ShortcutKey::key(KeyCode::Esc)],
                Command::FirstPage,
            ),
            Err(SequenceRegistrationError::ReservedKeyInSequence)
        );
        assert_eq!(
            registry.register_numeric_prefix(ConditionExpr::Always, ShortcutKey::char('5')),
            Err(SequenceRegistrationError::InvalidNumericSuffix)
        );
        assert_eq!(
            registry.register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::new(KeyCode::Char('a'), KeyModifiers::SHIFT)],
                Command::NextPage,
            ),
            Err(SequenceRegistrationError::ShiftCharBindingUnsupported)
        );
    }

    #[test]
    fn resolver_normalizes_shift_ctrl_shift_and_meta_keys() {
        let mut registry = SequenceRegistry::new();
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('G')],
                Command::LastPage,
            )
            .expect("uppercase char binding should register");
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::new(
                    KeyCode::Char('O'),
                    KeyModifiers::CONTROL | KeyModifiers::SHIFT,
                )],
                Command::HistoryBack,
            )
            .expect("Ctrl+Shift+letter should normalize to Ctrl+letter");
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::alt('b')],
                Command::TextMovePrevWord,
            )
            .expect("Alt+letter binding should register");
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::new(KeyCode::Backspace, KeyModifiers::ALT)],
                Command::TextDeletePrevWord,
            )
            .expect("Alt+Backspace binding should register");
        let mut resolver = SequenceResolver::new(registry, DEFAULT_SEQUENCE_TIMEOUT);

        let cases = [
            (
                KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT),
                Command::LastPage,
            ),
            (
                KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
                Command::HistoryBack,
            ),
            (
                KeyEvent::new(
                    KeyCode::Char('O'),
                    KeyModifiers::CONTROL | KeyModifiers::SHIFT,
                ),
                Command::HistoryBack,
            ),
            (
                KeyEvent::new(KeyCode::Char('b'), KeyModifiers::META),
                Command::TextMovePrevWord,
            ),
            (
                KeyEvent::new(KeyCode::Backspace, KeyModifiers::META),
                Command::TextDeletePrevWord,
            ),
        ];

        for (key, expected) in cases {
            assert_eq!(
                handle_normal_key(&mut resolver, key),
                SequenceResolution::Dispatch(expected),
                "unexpected normalized resolution for {key:?}",
            );
        }
    }

    #[test]
    fn unsupported_modifier_input_clears_pending_sequence() {
        let mut registry = SequenceRegistry::new();
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('g'), ShortcutKey::char('g')],
                Command::LastPage,
            )
            .expect("multi-key binding should register");
        let mut resolver = SequenceResolver::new(registry, DEFAULT_SEQUENCE_TIMEOUT);

        assert_eq!(
            handle_normal_key(
                &mut resolver,
                KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE)
            ),
            SequenceResolution::Pending
        );

        let resolution = handle_normal_key(
            &mut resolver,
            KeyEvent::new(KeyCode::Char('k'), KeyModifiers::SUPER),
        );

        assert_eq!(resolution, SequenceResolution::Cleared);
        assert_eq!(resolver.pending_display(), None);
    }
}
