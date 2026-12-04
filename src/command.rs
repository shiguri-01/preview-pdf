use std::num::IntErrorKind;

use crate::error::{AppError, AppResult};
use crate::search::SearchMatcherKind;
use crate::viewport::{PageIndex, SpreadCover, SpreadDirection};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PaletteKind {
    Command,
    Search,
    SearchResults,
    History,
    Outline,
}

impl PaletteKind {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "command" => Some(Self::Command),
            "search" => Some(Self::Search),
            "search-results" => Some(Self::SearchResults),
            "history" => Some(Self::History),
            "outline" => Some(Self::Outline),
            _ => None,
        }
    }

    pub const fn supports_input_history(self) -> bool {
        matches!(self, Self::Command | Self::Search)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PaletteOpenOptions {
    pub initial_input: String,
    pub initial_selection_id: Option<String>,
}

impl PaletteOpenOptions {
    pub fn input(initial_input: impl Into<String>) -> Self {
        Self {
            initial_input: initial_input.into(),
            initial_selection_id: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanDirection {
    Left,
    Right,
    Up,
    Down,
}

impl PanDirection {
    pub const VALUES: [&'static str; 4] = ["left", "right", "up", "down"];

    pub fn values() -> &'static [&'static str] {
        &Self::VALUES
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "up" => Some(Self::Up),
            "down" => Some(Self::Down),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanAmount {
    DefaultStep,
    Cells(i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelpSection {
    Navigation,
    View,
    Search,
    Other,
}

impl HelpSection {
    pub const ALL: [Self; 4] = [Self::Navigation, Self::View, Self::Search, Self::Other];

    pub const fn title(self) -> &'static str {
        match self {
            Self::Navigation => "Navigation",
            Self::View => "View",
            Self::Search => "Search",
            Self::Other => "Other",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandInvocation {
    User,
    BindingOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandTarget {
    Any,
    Palette,
    Help,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgKind {
    I32,
    F32,
    String,
}

#[derive(Debug, Clone, Copy)]
pub enum ArgHint {
    None,
    Enum(fn() -> &'static [&'static str]),
}

#[derive(Debug, Clone, Copy)]
pub struct ArgSpec {
    pub name: &'static str,
    pub kind: ArgKind,
    pub required: bool,
    pub hint: ArgHint,
}

#[derive(Debug, Clone, Copy)]
pub struct CommandSpec {
    pub id: CommandId,
    pub name: &'static str,
    pub title: &'static str,
    pub help_section: Option<HelpSection>,
    pub args: &'static [ArgSpec],
    pub invocation: CommandInvocation,
    pub target: CommandTarget,
    pub requires_search: bool,
    pub requires_palette_input_history: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum CommandId {
    NextPage = 0,
    PrevPage,
    FirstPage,
    LastPage,
    GotoPage,
    SetZoom,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    Pan,
    LayoutSingle,
    LayoutSpread,
    OpenPalette,
    ClosePalette,
    PaletteSubmit,
    PaletteComplete,
    PaletteSelectNext,
    PaletteSelectPrev,
    PaletteInputHistoryOlder,
    PaletteInputHistoryNewer,
    OpenHelp,
    CloseHelp,
    HelpScrollDown,
    HelpScrollUp,
    OpenSearch,
    OpenSearchResults,
    NextSearchHit,
    PrevSearchHit,
    CancelSearch,
    HistoryBack,
    HistoryForward,
    OpenHistory,
    OpenOutline,
    ReloadDocument,
    Quit,
}

impl CommandId {
    pub const fn spec(self) -> &'static CommandSpec {
        &COMMAND_SPECS[self as usize]
    }
}

const NO_ARGS: [ArgSpec; 0] = [];
const ARGS_GOTO_PAGE: [ArgSpec; 1] = [ArgSpec {
    name: "page",
    kind: ArgKind::I32,
    required: true,
    hint: ArgHint::None,
}];
const ARGS_ZOOM: [ArgSpec; 1] = [ArgSpec {
    name: "ratio",
    kind: ArgKind::F32,
    required: true,
    hint: ArgHint::None,
}];
const ARGS_PAN: [ArgSpec; 2] = [
    ArgSpec {
        name: "direction",
        kind: ArgKind::String,
        required: true,
        hint: ArgHint::Enum(PanDirection::values),
    },
    ArgSpec {
        name: "amount",
        kind: ArgKind::I32,
        required: false,
        hint: ArgHint::None,
    },
];
const SPREAD_DIRECTIONS: [&str; 2] = ["ltr", "rtl"];
const SPREAD_COVERS: [&str; 2] = ["paired", "cover"];
fn spread_direction_values() -> &'static [&'static str] {
    &SPREAD_DIRECTIONS
}
fn spread_cover_values() -> &'static [&'static str] {
    &SPREAD_COVERS
}
const ARGS_LAYOUT_SPREAD: [ArgSpec; 2] = [
    ArgSpec {
        name: "direction",
        kind: ArgKind::String,
        required: false,
        hint: ArgHint::Enum(spread_direction_values),
    },
    ArgSpec {
        name: "cover-policy",
        kind: ArgKind::String,
        required: false,
        hint: ArgHint::Enum(spread_cover_values),
    },
];
const ARGS_OPEN_PALETTE: [ArgSpec; 2] = [
    ArgSpec {
        name: "kind",
        kind: ArgKind::String,
        required: true,
        hint: ArgHint::None,
    },
    ArgSpec {
        name: "seed",
        kind: ArgKind::String,
        required: false,
        hint: ArgHint::None,
    },
];

pub static COMMAND_SPECS: [CommandSpec; 35] = [
    CommandSpec {
        id: CommandId::NextPage,
        name: "next-page",
        title: "Next Page",
        help_section: Some(HelpSection::Navigation),
        args: &NO_ARGS,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::PrevPage,
        name: "prev-page",
        title: "Previous Page",
        help_section: Some(HelpSection::Navigation),
        args: &NO_ARGS,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::FirstPage,
        name: "first-page",
        title: "First Page",
        help_section: Some(HelpSection::Navigation),
        args: &NO_ARGS,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::LastPage,
        name: "last-page",
        title: "Last Page",
        help_section: Some(HelpSection::Navigation),
        args: &NO_ARGS,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::GotoPage,
        name: "goto-page",
        title: "Go to Page",
        help_section: Some(HelpSection::Navigation),
        args: &ARGS_GOTO_PAGE,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::SetZoom,
        name: "zoom",
        title: "Zoom",
        help_section: None,
        args: &ARGS_ZOOM,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::ZoomIn,
        name: "zoom-in",
        title: "Zoom In",
        help_section: Some(HelpSection::View),
        args: &NO_ARGS,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::ZoomOut,
        name: "zoom-out",
        title: "Zoom Out",
        help_section: Some(HelpSection::View),
        args: &NO_ARGS,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::ZoomReset,
        name: "zoom-reset",
        title: "Reset Zoom",
        help_section: Some(HelpSection::View),
        args: &NO_ARGS,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::Pan,
        name: "pan",
        title: "Pan",
        help_section: Some(HelpSection::View),
        args: &ARGS_PAN,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::LayoutSingle,
        name: "layout-single",
        title: "Single Page Layout",
        help_section: None,
        args: &NO_ARGS,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::LayoutSpread,
        name: "layout-spread",
        title: "Spread Layout",
        help_section: None,
        args: &ARGS_LAYOUT_SPREAD,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::OpenPalette,
        name: "open-palette",
        title: "Command Palette",
        help_section: Some(HelpSection::Other),
        args: &ARGS_OPEN_PALETTE,
        invocation: CommandInvocation::BindingOnly,
        target: CommandTarget::Any,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::ClosePalette,
        name: "close-palette",
        title: "Close Palette",
        help_section: None,
        args: &NO_ARGS,
        invocation: CommandInvocation::BindingOnly,
        target: CommandTarget::Palette,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::PaletteSubmit,
        name: "palette.submit",
        title: "Submit Palette",
        help_section: None,
        args: &NO_ARGS,
        invocation: CommandInvocation::BindingOnly,
        target: CommandTarget::Palette,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::PaletteComplete,
        name: "palette.complete",
        title: "Complete Palette Input",
        help_section: None,
        args: &NO_ARGS,
        invocation: CommandInvocation::BindingOnly,
        target: CommandTarget::Palette,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::PaletteSelectNext,
        name: "palette.select-next",
        title: "Select Next Palette Item",
        help_section: None,
        args: &NO_ARGS,
        invocation: CommandInvocation::BindingOnly,
        target: CommandTarget::Palette,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::PaletteSelectPrev,
        name: "palette.select-prev",
        title: "Select Previous Palette Item",
        help_section: None,
        args: &NO_ARGS,
        invocation: CommandInvocation::BindingOnly,
        target: CommandTarget::Palette,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::PaletteInputHistoryOlder,
        name: "palette.input-history-older",
        title: "Recall Older Palette Input",
        help_section: None,
        args: &NO_ARGS,
        invocation: CommandInvocation::BindingOnly,
        target: CommandTarget::Palette,
        requires_search: false,
        requires_palette_input_history: true,
    },
    CommandSpec {
        id: CommandId::PaletteInputHistoryNewer,
        name: "palette.input-history-newer",
        title: "Recall Newer Palette Input",
        help_section: None,
        args: &NO_ARGS,
        invocation: CommandInvocation::BindingOnly,
        target: CommandTarget::Palette,
        requires_search: false,
        requires_palette_input_history: true,
    },
    CommandSpec {
        id: CommandId::OpenHelp,
        name: "help",
        title: "Help",
        help_section: Some(HelpSection::Other),
        args: &NO_ARGS,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::CloseHelp,
        name: "close-help",
        title: "Close Help",
        help_section: None,
        args: &NO_ARGS,
        invocation: CommandInvocation::BindingOnly,
        target: CommandTarget::Help,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::HelpScrollDown,
        name: "help-scroll-down",
        title: "Scroll Help Down",
        help_section: None,
        args: &NO_ARGS,
        invocation: CommandInvocation::BindingOnly,
        target: CommandTarget::Help,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::HelpScrollUp,
        name: "help-scroll-up",
        title: "Scroll Help Up",
        help_section: None,
        args: &NO_ARGS,
        invocation: CommandInvocation::BindingOnly,
        target: CommandTarget::Help,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::OpenSearch,
        name: "search",
        title: "Search",
        help_section: Some(HelpSection::Search),
        args: &NO_ARGS,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::OpenSearchResults,
        name: "search-results",
        title: "Open Search Results",
        help_section: Some(HelpSection::Search),
        args: &NO_ARGS,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: true,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::NextSearchHit,
        name: "next-search-hit",
        title: "Next Search Hit",
        help_section: Some(HelpSection::Search),
        args: &NO_ARGS,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: true,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::PrevSearchHit,
        name: "prev-search-hit",
        title: "Previous Search Hit",
        help_section: Some(HelpSection::Search),
        args: &NO_ARGS,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: true,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::CancelSearch,
        name: "cancel-search",
        title: "Cancel Search",
        help_section: Some(HelpSection::Other),
        args: &NO_ARGS,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: true,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::HistoryBack,
        name: "history-back",
        title: "History Back",
        help_section: Some(HelpSection::Navigation),
        args: &NO_ARGS,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::HistoryForward,
        name: "history-forward",
        title: "History Forward",
        help_section: Some(HelpSection::Navigation),
        args: &NO_ARGS,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::OpenHistory,
        name: "history",
        title: "Open History",
        help_section: Some(HelpSection::Navigation),
        args: &NO_ARGS,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::OpenOutline,
        name: "outline",
        title: "Open Outline",
        help_section: Some(HelpSection::Navigation),
        args: &NO_ARGS,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::ReloadDocument,
        name: "reload",
        title: "Reload PDF",
        help_section: Some(HelpSection::Other),
        args: &NO_ARGS,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: false,
        requires_palette_input_history: false,
    },
    CommandSpec {
        id: CommandId::Quit,
        name: "quit",
        title: "Quit",
        help_section: Some(HelpSection::Other),
        args: &NO_ARGS,
        invocation: CommandInvocation::User,
        target: CommandTarget::Any,
        requires_search: false,
        requires_palette_input_history: false,
    },
];

#[derive(Debug, Clone, PartialEq)]
pub enum BoundCommand {
    NextPage,
    PrevPage,
    FirstPage,
    LastPage,
    GotoPage(PageIndex),
    SetZoom(f32),
    ZoomIn,
    ZoomOut,
    ZoomReset,
    Pan {
        direction: PanDirection,
        amount: PanAmount,
    },
    LayoutSingle,
    LayoutSpread {
        direction: Option<SpreadDirection>,
        cover: Option<SpreadCover>,
    },
    OpenPalette {
        kind: PaletteKind,
        options: PaletteOpenOptions,
    },
    ClosePalette,
    PaletteSubmit,
    PaletteComplete,
    PaletteSelectNext,
    PaletteSelectPrev,
    PaletteInputHistoryOlder,
    PaletteInputHistoryNewer,
    OpenHelp,
    CloseHelp,
    HelpScrollDown,
    HelpScrollUp,
    OpenSearch,
    OpenSearchResults,
    NextSearchHit,
    PrevSearchHit,
    CancelSearch,
    HistoryBack,
    HistoryForward,
    OpenHistory,
    OpenOutline,
    ReloadDocument,
    Quit,
}

impl BoundCommand {
    pub const fn id(&self) -> CommandId {
        match self {
            Self::NextPage => CommandId::NextPage,
            Self::PrevPage => CommandId::PrevPage,
            Self::FirstPage => CommandId::FirstPage,
            Self::LastPage => CommandId::LastPage,
            Self::GotoPage(_) => CommandId::GotoPage,
            Self::SetZoom(_) => CommandId::SetZoom,
            Self::ZoomIn => CommandId::ZoomIn,
            Self::ZoomOut => CommandId::ZoomOut,
            Self::ZoomReset => CommandId::ZoomReset,
            Self::Pan { .. } => CommandId::Pan,
            Self::LayoutSingle => CommandId::LayoutSingle,
            Self::LayoutSpread { .. } => CommandId::LayoutSpread,
            Self::OpenPalette { .. } => CommandId::OpenPalette,
            Self::ClosePalette => CommandId::ClosePalette,
            Self::PaletteSubmit => CommandId::PaletteSubmit,
            Self::PaletteComplete => CommandId::PaletteComplete,
            Self::PaletteSelectNext => CommandId::PaletteSelectNext,
            Self::PaletteSelectPrev => CommandId::PaletteSelectPrev,
            Self::PaletteInputHistoryOlder => CommandId::PaletteInputHistoryOlder,
            Self::PaletteInputHistoryNewer => CommandId::PaletteInputHistoryNewer,
            Self::OpenHelp => CommandId::OpenHelp,
            Self::CloseHelp => CommandId::CloseHelp,
            Self::HelpScrollDown => CommandId::HelpScrollDown,
            Self::HelpScrollUp => CommandId::HelpScrollUp,
            Self::OpenSearch => CommandId::OpenSearch,
            Self::OpenSearchResults => CommandId::OpenSearchResults,
            Self::NextSearchHit => CommandId::NextSearchHit,
            Self::PrevSearchHit => CommandId::PrevSearchHit,
            Self::CancelSearch => CommandId::CancelSearch,
            Self::HistoryBack => CommandId::HistoryBack,
            Self::HistoryForward => CommandId::HistoryForward,
            Self::OpenHistory => CommandId::OpenHistory,
            Self::OpenOutline => CommandId::OpenOutline,
            Self::ReloadDocument => CommandId::ReloadDocument,
            Self::Quit => CommandId::Quit,
        }
    }

    pub const fn spec(&self) -> &'static CommandSpec {
        self.id().spec()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Command(BoundCommand),
    SubmitSearch {
        query: String,
        matcher: SearchMatcherKind,
    },
    JumpSearchResult {
        page: PageIndex,
    },
    JumpHistory {
        entry_id: u64,
    },
    JumpOutline {
        page: PageIndex,
        title: String,
    },
}

pub fn find_command_spec(name: &str) -> Option<&'static CommandSpec> {
    COMMAND_SPECS.iter().find(|spec| spec.name == name)
}

pub fn first_token(input: &str) -> &str {
    let trimmed = input.trim_start();
    match trimmed.find(char::is_whitespace) {
        Some(index) => &trimmed[..index],
        None => trimmed,
    }
}

pub fn parse_command_text(input: &str) -> AppResult<BoundCommand> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(AppError::invalid_argument("command must not be empty"));
    }

    let (name, args_text) = match trimmed.find(char::is_whitespace) {
        Some(index) => (&trimmed[..index], trimmed[index..].trim_start()),
        None => (trimmed, ""),
    };
    let spec =
        find_command_spec(name).ok_or_else(|| AppError::invalid_argument("unknown command id"))?;

    match spec.id {
        CommandId::NextPage => no_args(name, args_text, BoundCommand::NextPage),
        CommandId::PrevPage => no_args(name, args_text, BoundCommand::PrevPage),
        CommandId::FirstPage => no_args(name, args_text, BoundCommand::FirstPage),
        CommandId::LastPage => no_args(name, args_text, BoundCommand::LastPage),
        CommandId::GotoPage => parse_goto_page(args_text),
        CommandId::SetZoom => parse_zoom(args_text),
        CommandId::ZoomIn => no_args(name, args_text, BoundCommand::ZoomIn),
        CommandId::ZoomOut => no_args(name, args_text, BoundCommand::ZoomOut),
        CommandId::ZoomReset => no_args(name, args_text, BoundCommand::ZoomReset),
        CommandId::Pan => parse_pan(args_text),
        CommandId::LayoutSingle => no_args(name, args_text, BoundCommand::LayoutSingle),
        CommandId::LayoutSpread => parse_layout_spread(args_text),
        CommandId::OpenPalette => parse_open_palette(args_text),
        CommandId::ClosePalette => no_args(name, args_text, BoundCommand::ClosePalette),
        CommandId::PaletteSubmit => no_args(name, args_text, BoundCommand::PaletteSubmit),
        CommandId::PaletteComplete => no_args(name, args_text, BoundCommand::PaletteComplete),
        CommandId::PaletteSelectNext => no_args(name, args_text, BoundCommand::PaletteSelectNext),
        CommandId::PaletteSelectPrev => no_args(name, args_text, BoundCommand::PaletteSelectPrev),
        CommandId::PaletteInputHistoryOlder => {
            no_args(name, args_text, BoundCommand::PaletteInputHistoryOlder)
        }
        CommandId::PaletteInputHistoryNewer => {
            no_args(name, args_text, BoundCommand::PaletteInputHistoryNewer)
        }
        CommandId::OpenHelp => no_args(name, args_text, BoundCommand::OpenHelp),
        CommandId::CloseHelp => no_args(name, args_text, BoundCommand::CloseHelp),
        CommandId::HelpScrollDown => no_args(name, args_text, BoundCommand::HelpScrollDown),
        CommandId::HelpScrollUp => no_args(name, args_text, BoundCommand::HelpScrollUp),
        CommandId::OpenSearch => no_args(name, args_text, BoundCommand::OpenSearch),
        CommandId::OpenSearchResults => no_args(name, args_text, BoundCommand::OpenSearchResults),
        CommandId::NextSearchHit => no_args(name, args_text, BoundCommand::NextSearchHit),
        CommandId::PrevSearchHit => no_args(name, args_text, BoundCommand::PrevSearchHit),
        CommandId::CancelSearch => no_args(name, args_text, BoundCommand::CancelSearch),
        CommandId::HistoryBack => no_args(name, args_text, BoundCommand::HistoryBack),
        CommandId::HistoryForward => no_args(name, args_text, BoundCommand::HistoryForward),
        CommandId::OpenHistory => no_args(name, args_text, BoundCommand::OpenHistory),
        CommandId::OpenOutline => no_args(name, args_text, BoundCommand::OpenOutline),
        CommandId::ReloadDocument => no_args(name, args_text, BoundCommand::ReloadDocument),
        CommandId::Quit => no_args(name, args_text, BoundCommand::Quit),
    }
}

pub fn parse_user_command_text(input: &str, search_active: bool) -> AppResult<BoundCommand> {
    let cmd = parse_command_text(input)?;
    let spec = cmd.spec();
    if spec.invocation != CommandInvocation::User {
        return Err(AppError::invalid_argument(format!(
            "{} cannot be invoked directly",
            spec.name
        )));
    }
    if spec.requires_search && !search_active {
        return Err(AppError::invalid_argument(format!(
            "{} requires an active search",
            spec.name
        )));
    }
    Ok(cmd)
}

fn no_args(name: &str, args_text: &str, cmd: BoundCommand) -> AppResult<BoundCommand> {
    if args_text.is_empty() {
        Ok(cmd)
    } else {
        Err(AppError::invalid_argument(format!(
            "{name} does not accept arguments"
        )))
    }
}

fn parse_goto_page(args_text: &str) -> AppResult<BoundCommand> {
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
    Ok(BoundCommand::GotoPage(PageIndex::new((page - 1) as usize)))
}

fn parse_zoom(args_text: &str) -> AppResult<BoundCommand> {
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
    Ok(BoundCommand::SetZoom(value))
}

fn parse_pan(args_text: &str) -> AppResult<BoundCommand> {
    let parts: Vec<&str> = args_text.split_whitespace().collect();
    if parts.is_empty() {
        return Err(AppError::invalid_argument(
            "pan requires direction [amount]",
        ));
    }
    if parts.len() > 2 {
        return Err(AppError::invalid_argument("pan accepts direction [amount]"));
    }
    let direction = PanDirection::parse(parts[0]).ok_or_else(|| {
        AppError::invalid_argument("pan direction must be one of: left, right, up, down")
    })?;
    let amount = match parts.get(1) {
        Some(value_text) => PanAmount::Cells(match value_text.parse::<i32>() {
            Ok(amount) => amount,
            Err(err) => match err.kind() {
                IntErrorKind::PosOverflow => i32::MAX,
                IntErrorKind::NegOverflow => i32::MIN,
                _ => return Err(AppError::invalid_argument("pan amount must be an integer")),
            },
        }),
        None => PanAmount::DefaultStep,
    };
    Ok(BoundCommand::Pan { direction, amount })
}

fn parse_layout_spread(args_text: &str) -> AppResult<BoundCommand> {
    let trimmed = args_text.trim();
    if trimmed.is_empty() {
        return Ok(BoundCommand::LayoutSpread {
            direction: None,
            cover: None,
        });
    }
    let mut parts = trimmed.split_whitespace();
    let direction_text = parts.next().expect("trimmed non-empty yields token");
    let direction = match direction_text {
        "ltr" => SpreadDirection::Ltr,
        "rtl" => SpreadDirection::Rtl,
        _ => return Err(AppError::invalid_argument("unknown spread direction")),
    };
    let cover = parts
        .next()
        .map(|policy_text| match policy_text {
            "paired" => Ok(SpreadCover::Paired),
            "cover" => Ok(SpreadCover::Cover),
            _ => Err(AppError::invalid_argument("unknown spread cover policy")),
        })
        .transpose()?;
    if parts.next().is_some() {
        return Err(AppError::invalid_argument(
            "layout-spread accepts at most 2 arguments",
        ));
    }
    Ok(BoundCommand::LayoutSpread {
        direction: Some(direction),
        cover,
    })
}

fn parse_open_palette(args_text: &str) -> AppResult<BoundCommand> {
    let trimmed = args_text.trim();
    if trimmed.is_empty() {
        return Err(AppError::invalid_argument(
            "open-palette requires 1 argument: kind",
        ));
    }
    let (kind_text, input) = match trimmed.find(char::is_whitespace) {
        Some(index) => (trimmed[..index].trim(), trimmed[index..].trim_start()),
        None => (trimmed, ""),
    };
    let kind = PaletteKind::parse(kind_text)
        .ok_or_else(|| AppError::invalid_argument("unknown palette kind"))?;
    Ok(BoundCommand::OpenPalette {
        kind,
        options: PaletteOpenOptions::input(input),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use crate::viewport::{PageIndex, SpreadCover, SpreadDirection};

    use super::{
        BoundCommand, COMMAND_SPECS, PaletteKind, PaletteOpenOptions, PanAmount, PanDirection,
        find_command_spec, parse_command_text, parse_user_command_text,
    };

    #[test]
    fn command_catalog_invariants_match_enum_indices_and_unique_names() {
        let mut names = HashSet::new();
        for (idx, spec) in COMMAND_SPECS.iter().enumerate() {
            assert!(!spec.name.is_empty());
            assert!(
                names.insert(spec.name),
                "duplicate command name: {}",
                spec.name
            );
            assert_eq!(spec.id as usize, idx, "COMMAND_SPECS index mismatch");
            assert_eq!(spec.id.spec().name, spec.name);
            assert_eq!(
                find_command_spec(spec.name).map(|found| found.id),
                Some(spec.id)
            );
        }
    }

    #[test]
    fn parse_command_text_accepts_valid_commands_and_arguments() {
        assert_eq!(
            parse_command_text("  goto-page 3  ").expect("goto-page"),
            BoundCommand::GotoPage(PageIndex::new(2))
        );
        assert_eq!(
            parse_command_text("zoom 1.5").expect("zoom"),
            BoundCommand::SetZoom(1.5)
        );
        assert_eq!(
            parse_command_text("pan right").expect("pan default"),
            BoundCommand::Pan {
                direction: PanDirection::Right,
                amount: PanAmount::DefaultStep,
            }
        );
        assert_eq!(
            parse_command_text("pan left 10").expect("pan cells"),
            BoundCommand::Pan {
                direction: PanDirection::Left,
                amount: PanAmount::Cells(10),
            }
        );
        assert_eq!(
            parse_command_text("pan down 99999999999999").expect("pan pos overflow"),
            BoundCommand::Pan {
                direction: PanDirection::Down,
                amount: PanAmount::Cells(i32::MAX),
            }
        );
        assert_eq!(
            parse_command_text("pan up -99999999999999").expect("pan neg overflow"),
            BoundCommand::Pan {
                direction: PanDirection::Up,
                amount: PanAmount::Cells(i32::MIN),
            }
        );
        assert_eq!(
            parse_command_text("layout-spread").expect("layout-spread default"),
            BoundCommand::LayoutSpread {
                direction: None,
                cover: None,
            }
        );
        assert_eq!(
            parse_command_text("layout-spread rtl cover").expect("layout-spread args"),
            BoundCommand::LayoutSpread {
                direction: Some(SpreadDirection::Rtl),
                cover: Some(SpreadCover::Cover),
            }
        );
        assert_eq!(
            parse_command_text("open-palette command goto-page 2").expect("open-palette"),
            BoundCommand::OpenPalette {
                kind: PaletteKind::Command,
                options: PaletteOpenOptions::input("goto-page 2"),
            }
        );
    }

    #[test]
    fn parse_command_text_rejects_malformed_and_extra_arguments() {
        for invalid in [
            "",
            "   ",
            "no-such-command",
            "quit extra",
            "goto-page",
            "goto-page 0",
            "goto-page -1",
            "goto-page abc",
            "goto-page 1 2",
            "zoom",
            "zoom abc",
            "zoom 1.0 2.0",
            "pan",
            "pan sideways",
            "pan left abc",
            "pan left 1 2",
            "layout-spread sideways",
            "layout-spread ltr invalid",
            "layout-spread ltr cover extra",
            "open-palette",
            "open-palette unknown",
        ] {
            assert!(
                parse_command_text(invalid).is_err(),
                "expected error for {invalid:?}"
            );
        }
    }

    #[test]
    fn parse_user_command_text_enforces_invocation_and_search_preconditions() {
        assert!(parse_user_command_text("palette-submit", false).is_err());
        assert!(parse_user_command_text("close-help", true).is_err());

        assert!(parse_user_command_text("next-search-hit", false).is_err());
        assert!(parse_user_command_text("cancel-search", false).is_err());

        assert_eq!(
            parse_user_command_text("next-search-hit", true).expect("active search allows hit"),
            BoundCommand::NextSearchHit
        );
        assert_eq!(
            parse_user_command_text("cancel-search", true).expect("active search allows cancel"),
            BoundCommand::CancelSearch
        );
    }
}
