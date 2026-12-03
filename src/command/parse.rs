use std::num::IntErrorKind;

use crate::error::{AppError, AppResult};
use crate::palette::{PaletteKind, PaletteOpenOptions};

use super::catalog::{self, Command};
use super::spec::{CommandPolicyContext, find_command_spec, validate_command_id_for_policy};
use super::types::{
    PanAmount, PanDirection, SearchMatcherKind, SpreadCoverPolicyArg, SpreadDirectionArg,
};

pub fn parse_command_text(input: &str) -> AppResult<Command> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(AppError::invalid_argument("command must not be empty"));
    }

    let (id, args_text) = match trimmed.find(char::is_whitespace) {
        Some(index) => (&trimmed[..index], trimmed[index..].trim_start()),
        None => (trimmed, ""),
    };

    if find_command_spec(id).is_none() {
        return Err(AppError::invalid_argument("unknown command id"));
    }

    catalog::parse_registered_command(id, args_text)
}

pub fn parse_invocable_command_text(
    input: &str,
    ctx: &CommandPolicyContext<'_>,
) -> AppResult<Command> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(AppError::invalid_argument("command must not be empty"));
    }

    let id = first_token(trimmed);
    validate_command_id_for_policy(id, ctx)?;
    parse_command_text(trimmed)
}

pub(crate) fn first_token(input: &str) -> &str {
    let trimmed = input.trim_start();
    match trimmed.find(char::is_whitespace) {
        Some(index) => &trimmed[..index],
        None => trimmed,
    }
}

pub(super) fn parse_no_args(id: &str, args_text: &str, cmd: Command) -> AppResult<Command> {
    if args_text.is_empty() {
        return Ok(cmd);
    }

    Err(AppError::invalid_argument(format!(
        "{id} does not accept arguments"
    )))
}

pub(super) fn parse_open_palette(args_text: &str) -> AppResult<Command> {
    let trimmed = args_text.trim();
    if trimmed.is_empty() {
        return Err(AppError::invalid_argument(
            "open-palette requires 1 argument: kind",
        ));
    }

    let (kind_text, input) = match trimmed.find(char::is_whitespace) {
        Some(index) => {
            let kind = trimmed[..index].trim();
            let input = trimmed[index..].trim_start();
            (kind, input)
        }
        None => (trimmed, ""),
    };

    let kind =
        PaletteKind::parse(kind_text).ok_or(AppError::invalid_argument("unknown palette kind"))?;
    let options = PaletteOpenOptions {
        initial_input: input.to_string(),
        initial_selection_id: None,
    };

    Ok(Command::OpenPalette { kind, options })
}

pub(super) fn parse_text_insert(args_text: &str) -> AppResult<Command> {
    let text = args_text.to_string();
    if text.is_empty() {
        return Err(AppError::invalid_argument(
            "text.insert requires 1 argument: text",
        ));
    }

    Ok(Command::TextInsert { text })
}

pub(super) fn parse_goto_page(args_text: &str) -> AppResult<Command> {
    let mut parts = args_text.split_whitespace();
    let Some(page_text) = parts.next() else {
        return Err(AppError::invalid_argument(
            "goto-page requires 1 argument: page",
        ));
    };
    if parts.next().is_some() {
        return Err(AppError::invalid_argument(
            "goto-page accepts exactly 1 argument",
        ));
    }

    let page = page_text
        .parse::<i32>()
        .map_err(|_| AppError::invalid_argument("goto-page page must be an integer"))?;
    if page < 1 {
        return Err(AppError::invalid_argument("page number must be >= 1"));
    }

    Ok(Command::GotoPage {
        page: page as usize,
    })
}

pub(super) fn parse_zoom(args_text: &str) -> AppResult<Command> {
    let mut parts = args_text.split_whitespace();
    let Some(value_text) = parts.next() else {
        return Err(AppError::invalid_argument(
            "zoom requires 1 argument: ratio",
        ));
    };
    if parts.next().is_some() {
        return Err(AppError::invalid_argument(
            "zoom accepts exactly 1 argument",
        ));
    }

    let value = value_text
        .parse::<f32>()
        .map_err(|_| AppError::invalid_argument("zoom ratio must be f32"))?;

    Ok(Command::SetZoom { value })
}

pub(super) fn parse_pan(args_text: &str) -> AppResult<Command> {
    let parts = args_text.split_whitespace().collect::<Vec<_>>();
    if parts.is_empty() {
        return Err(AppError::invalid_argument(
            "pan requires direction [amount]",
        ));
    }

    if parts.len() > 2 {
        return Err(AppError::invalid_argument("pan accepts direction [amount]"));
    }

    let Some((direction, amount)) = parse_pan_direction(&parts)? else {
        return Err(AppError::invalid_argument(
            "pan direction must be one of: left, right, up, down",
        ));
    };

    Ok(Command::Pan { direction, amount })
}

fn parse_pan_direction(parts: &[&str]) -> AppResult<Option<(PanDirection, PanAmount)>> {
    let Some(direction) = parse_pan_direction_token(parts[0]) else {
        return Ok(None);
    };

    let amount = match parts.get(1) {
        Some(value_text) => PanAmount::Cells(parse_pan_amount(value_text)?),
        None => PanAmount::DefaultStep,
    };
    Ok(Some((direction, amount)))
}

fn parse_pan_amount(value_text: &str) -> AppResult<i32> {
    match value_text.parse::<i32>() {
        Ok(amount) => Ok(amount),
        Err(err) => match err.kind() {
            // Treat numeric overflow as a silent clamp so huge pan inputs behave like
            // ordinary edge-limited movement instead of surfacing an implementation limit.
            IntErrorKind::PosOverflow => Ok(i32::MAX),
            IntErrorKind::NegOverflow => Ok(i32::MIN),
            _ => Err(AppError::invalid_argument("pan amount must be an integer")),
        },
    }
}

fn parse_pan_direction_token(value: &str) -> Option<PanDirection> {
    PanDirection::parse(value)
}

pub(super) fn parse_page_layout_spread(args_text: &str) -> AppResult<Command> {
    let trimmed = args_text.trim();
    if trimmed.is_empty() {
        return Ok(Command::PageLayoutSpread {
            direction: None,
            cover_policy: None,
        });
    }

    let mut parts = trimmed.split_whitespace();
    let Some(direction_text) = parts.next() else {
        unreachable!("trimmed non-empty input should yield one token");
    };
    let direction = SpreadDirectionArg::parse(direction_text)
        .ok_or(AppError::invalid_argument("unknown spread direction"))?;
    let cover_policy = parts
        .next()
        .map(|policy_text| {
            SpreadCoverPolicyArg::parse(policy_text)
                .ok_or(AppError::invalid_argument("unknown spread cover policy"))
        })
        .transpose()?;
    if parts.next().is_some() {
        return Err(AppError::invalid_argument(
            "layout-spread accepts at most 2 arguments",
        ));
    }

    Ok(Command::PageLayoutSpread {
        direction: Some(direction),
        cover_policy,
    })
}

pub(super) fn parse_submit_search(args_text: &str) -> AppResult<Command> {
    let trimmed = args_text.trim();
    if trimmed.is_empty() {
        return Err(AppError::invalid_argument(
            "submit-search requires at least 1 argument: query",
        ));
    }

    let mut query = trimmed.to_string();
    let mut matcher = SearchMatcherKind::ContainsInsensitive;

    if let Some((head, tail)) = split_last_token(trimmed)
        && let Some(parsed) = SearchMatcherKind::parse(tail)
    {
        if head.trim().is_empty() {
            return Err(AppError::invalid_argument(
                "submit-search requires at least 1 argument: query",
            ));
        }
        query = head.trim().to_string();
        matcher = parsed;
    }

    Ok(Command::SubmitSearch { query, matcher })
}

pub(super) fn parse_search_goto(args_text: &str) -> AppResult<Command> {
    let mut parts = args_text.split_whitespace();
    let Some(page_text) = parts.next() else {
        return Err(AppError::invalid_argument(
            "search-goto requires 1 argument: page",
        ));
    };
    if parts.next().is_some() {
        return Err(AppError::invalid_argument(
            "search-goto accepts exactly 1 argument",
        ));
    }

    let page = page_text
        .parse::<i32>()
        .map_err(|_| AppError::invalid_argument("search-goto page must be an integer"))?;
    if page < 1 {
        return Err(AppError::invalid_argument("page number must be >= 1"));
    }

    Ok(Command::SearchResultGoto {
        page: page as usize,
    })
}

pub(super) fn parse_history_goto(args_text: &str) -> AppResult<Command> {
    let mut parts = args_text.split_whitespace();
    let Some(page_text) = parts.next() else {
        return Err(AppError::invalid_argument(
            "history-goto requires 1 argument: page",
        ));
    };
    if parts.next().is_some() {
        return Err(AppError::invalid_argument(
            "history-goto accepts exactly 1 argument",
        ));
    }

    let page = page_text
        .parse::<i32>()
        .map_err(|_| AppError::invalid_argument("history-goto page must be an integer"))?;
    if page < 1 {
        return Err(AppError::invalid_argument("page number must be >= 1"));
    }

    Ok(Command::HistoryGoto {
        page: page as usize,
    })
}

pub(super) fn parse_outline_goto(args_text: &str) -> AppResult<Command> {
    let trimmed = args_text.trim();
    if trimmed.is_empty() {
        return Err(AppError::invalid_argument(
            "outline-goto requires 2 arguments: page title",
        ));
    }

    let Some((page_text, title)) = trimmed.split_once(char::is_whitespace) else {
        return Err(AppError::invalid_argument(
            "outline-goto requires 2 arguments: page title",
        ));
    };

    let page = page_text
        .parse::<i32>()
        .map_err(|_| AppError::invalid_argument("outline-goto page must be an integer"))?;
    if page < 1 {
        return Err(AppError::invalid_argument("page number must be >= 1"));
    }

    let title = title.trim();
    if title.is_empty() {
        return Err(AppError::invalid_argument(
            "outline-goto requires 2 arguments: page title",
        ));
    }

    Ok(Command::OutlineGoto {
        page: (page - 1) as usize,
        title: title.to_string(),
    })
}

fn split_last_token(input: &str) -> Option<(&str, &str)> {
    let trimmed = input.trim_end();
    if trimmed.is_empty() {
        return None;
    }

    match trimmed.rfind(char::is_whitespace) {
        Some(index) => Some((&trimmed[..index], trimmed[index + 1..].trim_start())),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::parse_command_text;
    use crate::command::{
        ArgHint, ArgKind, ArgSpec, Command, PanAmount, PanDirection, SearchMatcherKind,
        SpreadCoverPolicyArg, SpreadDirectionArg, command_registry,
    };
    use crate::palette::{PaletteKind, PaletteOpenOptions};

    #[test]
    fn parses_commands_with_arguments() {
        let cases = [
            ("zoom 1.25", Command::SetZoom { value: 1.25 }),
            (
                "open-palette command",
                Command::OpenPalette {
                    kind: PaletteKind::Command,
                    options: PaletteOpenOptions::default(),
                },
            ),
            (
                "open-palette history b:11|c:12|f:13",
                Command::OpenPalette {
                    kind: PaletteKind::History,
                    options: PaletteOpenOptions::input("b:11|c:12|f:13"),
                },
            ),
            (
                "open-palette search needle",
                Command::OpenPalette {
                    kind: PaletteKind::Search,
                    options: PaletteOpenOptions::input("needle"),
                },
            ),
            (
                "open-palette outline appendix",
                Command::OpenPalette {
                    kind: PaletteKind::Outline,
                    options: PaletteOpenOptions::input("appendix"),
                },
            ),
            (
                "open-palette search-results needle",
                Command::OpenPalette {
                    kind: PaletteKind::SearchResults,
                    options: PaletteOpenOptions::input("needle"),
                },
            ),
            (
                "submit-search hello world",
                Command::SubmitSearch {
                    query: "hello world".to_string(),
                    matcher: SearchMatcherKind::ContainsInsensitive,
                },
            ),
            (
                "submit-search hello contains-sensitive",
                Command::SubmitSearch {
                    query: "hello".to_string(),
                    matcher: SearchMatcherKind::ContainsSensitive,
                },
            ),
            ("search-goto 8", Command::SearchResultGoto { page: 8 }),
            (
                "outline-goto 3 Chapter 1",
                Command::OutlineGoto {
                    page: 2,
                    title: "Chapter 1".to_string(),
                },
            ),
            (
                "layout-spread",
                Command::PageLayoutSpread {
                    direction: None,
                    cover_policy: None,
                },
            ),
            (
                "layout-spread rtl",
                Command::PageLayoutSpread {
                    direction: Some(SpreadDirectionArg::Rtl),
                    cover_policy: None,
                },
            ),
            (
                "layout-spread rtl cover",
                Command::PageLayoutSpread {
                    direction: Some(SpreadDirectionArg::Rtl),
                    cover_policy: Some(SpreadCoverPolicyArg::Cover),
                },
            ),
        ];

        for (input, expected) in cases {
            assert_eq!(
                parse_command_text(input).expect("parse should succeed"),
                expected,
                "unexpected parse result for {input:?}",
            );
        }
    }

    #[test]
    fn parses_pan_direction_amount_and_clamps_overflow() {
        let valid_cases = [
            ("pan down", PanDirection::Down, PanAmount::DefaultStep),
            ("pan left 3", PanDirection::Left, PanAmount::Cells(3)),
            ("pan down 0", PanDirection::Down, PanAmount::Cells(0)),
            ("pan left -3", PanDirection::Left, PanAmount::Cells(-3)),
            (
                "pan left -2147483648",
                PanDirection::Left,
                PanAmount::Cells(i32::MIN),
            ),
            (
                "pan right 999999999999",
                PanDirection::Right,
                PanAmount::Cells(i32::MAX),
            ),
            (
                "pan down -999999999999",
                PanDirection::Down,
                PanAmount::Cells(i32::MIN),
            ),
            (
                "pan up -999999999999",
                PanDirection::Up,
                PanAmount::Cells(i32::MIN),
            ),
        ];

        for (input, direction, amount) in valid_cases {
            assert_eq!(
                parse_command_text(input).expect("parse should succeed"),
                Command::Pan { direction, amount },
                "unexpected pan parse result for {input:?}",
            );
        }

        let err = parse_command_text("pan right nope").expect_err("non-integer should fail");
        assert_eq!(
            err.to_string(),
            "invalid argument: pan amount must be an integer"
        );
        let err = parse_command_text("pan sideways 4").expect_err("invalid direction should fail");
        assert_eq!(
            err.to_string(),
            "invalid argument: pan direction must be one of: left, right, up, down"
        );
    }

    #[test]
    fn no_arg_user_command_specs_parse_by_id() {
        for spec in command_registry().iter().filter(|spec| {
            spec.invocation == crate::command::CommandInvocationPolicy::User && spec.args.is_empty()
        }) {
            let command = parse_command_text(spec.id).unwrap_or_else(|err| {
                panic!("{} should parse without arguments: {}", spec.id, err)
            });
            assert_eq!(command.id(), spec.id);
        }
    }

    #[test]
    fn specs_with_required_args_reject_missing_args() {
        for spec in command_registry()
            .iter()
            .filter(|spec| spec.args.iter().any(|arg| arg.required))
        {
            assert!(
                parse_command_text(spec.id).is_err(),
                "{} should reject missing required arguments",
                spec.id
            );
        }
    }

    #[test]
    fn enum_argument_hints_are_accepted_by_parser() {
        for spec in command_registry() {
            for (arg_index, arg) in spec.args.iter().enumerate() {
                let ArgHint::Enum(values) = arg.hint else {
                    continue;
                };

                for value in values() {
                    let command_text = command_text_with_arg_value(spec, arg_index, value);
                    let command = parse_command_text(&command_text).unwrap_or_else(|err| {
                        panic!("{command_text:?} should parse enum value {value:?}: {err}")
                    });
                    assert_eq!(command.id(), spec.id);
                }
            }
        }
    }

    fn command_text_with_arg_value(
        spec: &crate::command::CommandSpec,
        arg_index: usize,
        value: &str,
    ) -> String {
        let args = spec
            .args
            .iter()
            .enumerate()
            .filter_map(|(index, arg)| {
                if index == arg_index {
                    return Some(value);
                }
                if index < arg_index {
                    return sample_arg(arg);
                }
                required_arg_sample(arg)
            })
            .collect::<Vec<_>>();

        if args.is_empty() {
            spec.id.to_string()
        } else {
            format!("{} {}", spec.id, args.join(" "))
        }
    }

    fn required_arg_sample(arg: &ArgSpec) -> Option<&'static str> {
        if !arg.required {
            return None;
        }

        sample_arg(arg)
    }

    fn sample_arg(arg: &ArgSpec) -> Option<&'static str> {
        Some(match arg.kind {
            ArgKind::F32 => "1.25",
            ArgKind::I32 => "1",
            ArgKind::String => match arg.hint {
                ArgHint::Enum(values) => values()[0],
                ArgHint::None => "value",
            },
        })
    }
}
