use crate::app::Mode;
use crate::condition::{
    RuntimeCondition, RuntimeConditionContext, evaluate_condition, first_unmet_condition,
};
use crate::error::{AppError, AppResult};

use super::catalog::{self, Command};
use super::types::{
    CommandInvocationPolicy, CommandInvocationSource, CommandRole, CommandSpec,
    CommandTargetRequirement,
};

pub fn command_registry() -> &'static [CommandSpec] {
    catalog::command_registry()
}

#[derive(Debug, Clone, Copy)]
pub struct CommandPolicyContext<'a> {
    pub source: CommandInvocationSource,
    pub runtime: RuntimeConditionContext<'a>,
}

pub fn find_command_spec(id: &str) -> Option<CommandSpec> {
    catalog::find_command_spec(id)
}

pub fn spec_for_command(command: &Command) -> Option<CommandSpec> {
    find_command_spec(command.id())
}

pub fn is_command_visible_in_palette(spec: CommandSpec, ctx: &CommandPolicyContext<'_>) -> bool {
    spec.role == CommandRole::UserIntent
        && spec.invocation == CommandInvocationPolicy::User
        && is_invocation_source_allowed(spec, ctx.source)
        && is_target_available(spec.target, ctx)
        && is_command_enabled(spec, ctx)
}

pub fn validate_command_id_for_policy(id: &str, ctx: &CommandPolicyContext<'_>) -> AppResult<()> {
    let Some(spec) = find_command_spec(id) else {
        return Err(AppError::invalid_argument("unknown command id"));
    };
    validate_command_spec_for_policy(spec, ctx)
}

pub fn validate_command_for_policy(
    command: &Command,
    ctx: &CommandPolicyContext<'_>,
) -> AppResult<()> {
    let Some(spec) = spec_for_command(command) else {
        return Err(AppError::unsupported(
            "command spec should exist for typed command",
        ));
    };
    validate_command_spec_for_policy(spec, ctx)
}

pub fn rejection_message_for_command(
    command: &Command,
    ctx: &CommandPolicyContext<'_>,
) -> Option<String> {
    validate_command_for_policy(command, ctx)
        .err()
        .map(app_error_message)
}

fn validate_command_spec_for_policy(
    spec: CommandSpec,
    ctx: &CommandPolicyContext<'_>,
) -> AppResult<()> {
    validate_command_spec_invocation_for_source(spec, ctx.source)?;

    if !is_target_available(spec.target, ctx) {
        return Err(AppError::invalid_argument(target_unavailable_message(spec)));
    }

    if !is_command_enabled(spec, ctx) {
        return Err(AppError::invalid_argument(disabled_message(spec, ctx)));
    }

    Ok(())
}

fn validate_command_spec_invocation_for_source(
    spec: CommandSpec,
    source: CommandInvocationSource,
) -> AppResult<()> {
    if is_invocation_source_allowed(spec, source) {
        return Ok(());
    }

    Err(AppError::invalid_argument(format!(
        "{} is an internal command and cannot be invoked directly",
        spec.id
    )))
}

fn is_command_enabled(spec: CommandSpec, ctx: &CommandPolicyContext<'_>) -> bool {
    evaluate_condition(spec.enabled_when, &ctx.runtime)
}

fn is_invocation_source_allowed(spec: CommandSpec, source: CommandInvocationSource) -> bool {
    match spec.invocation {
        CommandInvocationPolicy::User => {
            matches!(
                source,
                CommandInvocationSource::Binding | CommandInvocationSource::CommandPaletteInput
            )
        }
        CommandInvocationPolicy::BindingOnly => source == CommandInvocationSource::Binding,
        CommandInvocationPolicy::InternalOnly => source == CommandInvocationSource::Internal,
    }
}

fn is_target_available(target: CommandTargetRequirement, ctx: &CommandPolicyContext<'_>) -> bool {
    match target {
        CommandTargetRequirement::App => true,
        CommandTargetRequirement::ActivePalette => ctx.runtime.active_palette.is_some(),
        CommandTargetRequirement::ActiveHelp => ctx.runtime.mode == Mode::Help,
    }
}

fn disabled_message(spec: CommandSpec, ctx: &CommandPolicyContext<'_>) -> String {
    if let Some(condition) = first_unmet_condition(spec.enabled_when, &ctx.runtime) {
        return condition_unavailable_message(spec.id, condition);
    }

    format!("{} is unavailable", spec.id)
}

fn condition_unavailable_message(id: &str, condition: RuntimeCondition) -> String {
    match condition {
        RuntimeCondition::ModeIs(Mode::Normal) => {
            format!("{id} is unavailable outside normal mode")
        }
        RuntimeCondition::ModeIs(Mode::Palette) => {
            format!("{id} is unavailable outside palette mode")
        }
        RuntimeCondition::ModeIs(Mode::Help) | RuntimeCondition::HelpIsOpen => {
            format!("{id} is unavailable outside help")
        }
        RuntimeCondition::ModeIsNot(Mode::Normal) => {
            format!("{id} is unavailable in normal mode")
        }
        RuntimeCondition::ModeIsNot(Mode::Palette) => {
            format!("{id} is unavailable in palette mode")
        }
        RuntimeCondition::ModeIsNot(Mode::Help) | RuntimeCondition::HelpIsClosed => {
            format!("{id} is unavailable while help is closed")
        }
        RuntimeCondition::SearchIsActive => {
            format!("{id} is unavailable while search is inactive")
        }
        RuntimeCondition::SearchIsInactive => {
            format!("{id} is unavailable while search is active")
        }
        RuntimeCondition::PaletteIsOpen => {
            format!("{id} is unavailable without an active palette")
        }
        RuntimeCondition::PaletteIsClosed => {
            format!("{id} is unavailable while a palette is active")
        }
        RuntimeCondition::PaletteKindIs(kind) => {
            format!("{id} is unavailable outside the {} palette", kind.id())
        }
        RuntimeCondition::PaletteInputHistoryIsAvailable => {
            format!("{id} is unavailable without palette input history")
        }
        RuntimeCondition::PaletteInputHistoryIsUnavailable => {
            format!("{id} is unavailable while palette input history is available")
        }
        RuntimeCondition::PaletteInputIsEmpty => {
            format!("{id} is unavailable while palette input is not empty")
        }
        RuntimeCondition::PaletteInputIsNotEmpty => {
            format!("{id} is unavailable while palette input is empty")
        }
    }
}

fn target_unavailable_message(spec: CommandSpec) -> String {
    match spec.target {
        CommandTargetRequirement::App => format!("{} has no target", spec.id),
        CommandTargetRequirement::ActivePalette => {
            format!("{} is unavailable without an active palette", spec.id)
        }
        CommandTargetRequirement::ActiveHelp => {
            format!("{} is unavailable outside help", spec.id)
        }
    }
}

fn app_error_message(err: AppError) -> String {
    match err {
        AppError::InvalidArgument(message)
        | AppError::Unsupported(message)
        | AppError::Unimplemented(message) => message,
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use crate::app::Mode;
    use crate::condition::RuntimeConditionContext;
    use crate::extension::ExtensionUiSnapshot;
    use crate::palette::PaletteKind;

    use super::{
        CommandPolicyContext, command_registry, find_command_spec, is_command_visible_in_palette,
        validate_command_for_policy, validate_command_id_for_policy,
    };
    use crate::command::types::{CommandRole, CommandTargetRequirement};
    use crate::command::{Command, CommandInvocationPolicy, CommandInvocationSource, CommandSpec};
    use crate::condition::ConditionExpr;

    #[test]
    fn command_specs_have_unique_ids() {
        let mut seen = HashSet::new();

        for spec in command_registry() {
            assert!(seen.insert(spec.id), "duplicate command id: {}", spec.id);
        }
    }

    #[test]
    fn palette_visibility_requires_user_invocation_and_app_target() {
        let extensions = ExtensionUiSnapshot::default();
        let active_palette_ctx = policy_context(
            CommandInvocationSource::CommandPaletteInput,
            Mode::Normal,
            Some(PaletteKind::Command),
            &extensions,
        );
        let no_palette_ctx = policy_context(
            CommandInvocationSource::CommandPaletteInput,
            Mode::Normal,
            None,
            &extensions,
        );

        let user_spec = find_command_spec("next-page").expect("spec should exist");
        assert!(is_command_visible_in_palette(user_spec, &no_palette_ctx));

        for hidden_id in ["open-palette", "close-help", "submit-search"] {
            let spec = find_command_spec(hidden_id).expect("spec should exist");
            assert!(
                !is_command_visible_in_palette(spec, &active_palette_ctx),
                "{hidden_id} should be hidden from command palette"
            );
        }

        let palette_target_spec = CommandSpec {
            id: "test-palette-target",
            title: "Test Palette Target",
            args: &[],
            role: CommandRole::UserIntent,
            invocation: CommandInvocationPolicy::User,
            target: CommandTargetRequirement::ActivePalette,
            enabled_when: ConditionExpr::Always,
        };
        assert!(!is_command_visible_in_palette(
            palette_target_spec,
            &no_palette_ctx
        ));
    }

    #[test]
    fn policy_validation_enforces_invocation_source_matrix() {
        let extensions = ExtensionUiSnapshot::default();
        let binding_ctx = policy_context(
            CommandInvocationSource::Binding,
            Mode::Normal,
            None,
            &extensions,
        );
        let palette_input_ctx = policy_context(
            CommandInvocationSource::CommandPaletteInput,
            Mode::Normal,
            Some(PaletteKind::Command),
            &extensions,
        );
        let internal_ctx = policy_context(
            CommandInvocationSource::Internal,
            Mode::Normal,
            None,
            &extensions,
        );

        validate_command_for_policy(
            &Command::OpenPalette {
                kind: PaletteKind::Command,
                options: crate::palette::PaletteOpenOptions::default(),
            },
            &binding_ctx,
        )
        .expect("binding-only command should allow binding invocation");

        let err = validate_command_id_for_policy("open-palette", &palette_input_ctx)
            .expect_err("binding-only command should reject command palette input");
        assert!(err.to_string().contains("internal command"));

        let err = validate_command_id_for_policy("submit-search", &binding_ctx)
            .expect_err("internal command should reject binding invocation");
        assert!(err.to_string().contains("internal command"));

        validate_command_id_for_policy("submit-search", &internal_ctx)
            .expect("internal command should allow internal invocation");
    }

    #[test]
    fn policy_validation_enforces_runtime_conditions() {
        let extensions = ExtensionUiSnapshot::default();
        let normal_ctx = policy_context(
            CommandInvocationSource::Binding,
            Mode::Normal,
            None,
            &extensions,
        );

        for search_cmd in ["next-search-hit", "search-results"] {
            let err = validate_command_id_for_policy(search_cmd, &normal_ctx)
                .expect_err("search command should require active search");
            assert!(err.to_string().contains("search is inactive"));
        }

        let err = validate_command_id_for_policy("help-scroll-down", &normal_ctx)
            .expect_err("help scroll should require help mode");
        assert!(err.to_string().contains("outside help"));

        let help_ctx = policy_context(
            CommandInvocationSource::Binding,
            Mode::Help,
            None,
            &extensions,
        );
        validate_command_id_for_policy("help-scroll-down", &help_ctx)
            .expect("help scroll down should be available in help");
        validate_command_id_for_policy("help-scroll-up", &help_ctx)
            .expect("help scroll up should be available in help");

        let command_palette_ctx = policy_context(
            CommandInvocationSource::Binding,
            Mode::Palette,
            Some(PaletteKind::Command),
            &extensions,
        );
        validate_command_for_policy(&Command::PaletteInputHistoryOlder, &command_palette_ctx)
            .expect("command palette should support input history");

        let outline_palette_ctx = policy_context(
            CommandInvocationSource::Binding,
            Mode::Palette,
            Some(PaletteKind::Outline),
            &extensions,
        );
        let err =
            validate_command_for_policy(&Command::PaletteInputHistoryOlder, &outline_palette_ctx)
                .expect_err("outline palette should not support input history");
        assert!(err.to_string().contains("palette input history"));
    }

    fn policy_context<'a>(
        source: CommandInvocationSource,
        mode: Mode,
        active_palette: Option<PaletteKind>,
        extensions: &'a ExtensionUiSnapshot,
    ) -> CommandPolicyContext<'a> {
        CommandPolicyContext {
            source,
            runtime: RuntimeConditionContext::new(mode, active_palette, extensions),
        }
    }
}
