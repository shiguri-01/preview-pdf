use crossterm::event::KeyCode;

use crate::command::{
    Action, ArgHint, ArgKind, ArgSpec, COMMAND_SPECS, CommandId, CommandInvocation, CommandSpec,
    CommandTarget, PaletteKind, PaletteOpenOptions, find_command_spec, first_token,
    parse_user_command_text,
};
use crate::error::AppResult;
use crate::history::{HistoryLabel, HistoryViewEntry};
use crate::keymap::{
    KeyContext, Keymap, ShortcutKey, SurfaceMode, format_shortcut_alternatives_tight,
    format_shortcut_key,
};
use crate::outline::OutlineEntry;
use crate::search::SearchMatcherKind;
use crate::search::state::SearchPaletteEntry;

use super::{
    CandidateValue, InputHistoryRecord, PaletteCandidate, PaletteReadView, PaletteSubmitEffect,
    PaletteTextPart,
};

pub fn title(kind: PaletteKind) -> String {
    match kind {
        PaletteKind::Command => "Command".to_string(),
        PaletteKind::Search => "Search".to_string(),
        PaletteKind::SearchResults => "Search Results".to_string(),
        PaletteKind::History => "Navigation History".to_string(),
        PaletteKind::Outline => "Outline".to_string(),
    }
}

pub fn reset_selection_on_input_change(kind: PaletteKind) -> bool {
    !matches!(kind, PaletteKind::Search)
}

pub fn list(kind: PaletteKind, input: &str, view: &PaletteReadView<'_>) -> Vec<PaletteCandidate> {
    match kind {
        PaletteKind::Command => list_commands(input, view),
        PaletteKind::Search => list_search_matchers(),
        PaletteKind::SearchResults => list_search_results(input, view),
        PaletteKind::History => list_history(input, view),
        PaletteKind::Outline => list_outline(input, view),
    }
}

pub fn initial_selected_idx(
    kind: PaletteKind,
    view: &PaletteReadView<'_>,
    candidates: &[PaletteCandidate],
) -> Option<usize> {
    match kind {
        PaletteKind::SearchResults => {
            let visible = view.viewport.visible_pages(view.page_count);
            candidates.iter().position(|candidate| {
                matches!(
                    candidate.value,
                    CandidateValue::SearchResult { page, .. } if visible.contains(page)
                )
            })
        }
        PaletteKind::History => candidates
            .iter()
            .position(|c| matches!(c.value, CandidateValue::HistoryCurrent)),
        _ => None,
    }
}

pub fn on_tab(
    kind: PaletteKind,
    input: &str,
    _view: &PaletteReadView<'_>,
    selected: Option<&PaletteCandidate>,
) -> Option<String> {
    if kind != PaletteKind::Command {
        return None;
    }
    let candidate = selected?;
    match &candidate.value {
        CandidateValue::CommandEnumArg(value) => {
            let analysis = analyze_command_input(input);
            if analysis
                .active_argument
                .is_some_and(ActiveArgument::is_enum)
            {
                Some(apply_enum_completion(&analysis, value))
            } else {
                None
            }
        }
        CandidateValue::Command(spec) => Some(format!("{} ", spec.name)),
        _ => None,
    }
}

pub fn on_submit(
    kind: PaletteKind,
    input: &str,
    view: &PaletteReadView<'_>,
    selected: Option<&PaletteCandidate>,
) -> AppResult<PaletteSubmitEffect> {
    match kind {
        PaletteKind::Command => submit_command(input, view, selected),
        PaletteKind::Search => submit_search(input, selected),
        PaletteKind::SearchResults => Ok(submit_search_result(selected)),
        PaletteKind::History => Ok(submit_history(selected)),
        PaletteKind::Outline => Ok(submit_outline(selected)),
    }
}

pub fn assistive_text(
    kind: PaletteKind,
    input: &str,
    view: &PaletteReadView<'_>,
    _selected: Option<&PaletteCandidate>,
) -> Option<String> {
    let ctx = KeyContext {
        surface: SurfaceMode::Palette(kind),
        search_active: view.search.is_active(),
        palette_input_empty: input.is_empty(),
    };
    let enter = key_hint(
        view.keymap,
        &ctx,
        CommandId::PaletteSubmit,
        ShortcutKey::key(KeyCode::Enter),
    );
    let select = pair_hint(
        view.keymap,
        &ctx,
        CommandId::PaletteSelectPrev,
        CommandId::PaletteSelectNext,
        ShortcutKey::ctrl('p'),
        ShortcutKey::ctrl('n'),
    );
    let history = pair_hint(
        view.keymap,
        &ctx,
        CommandId::PaletteInputHistoryOlder,
        CommandId::PaletteInputHistoryNewer,
        ShortcutKey::key(KeyCode::Up),
        ShortcutKey::key(KeyCode::Down),
    );

    match kind {
        PaletteKind::Command => {
            let default_hint = format!("{enter} run   {select} select   {history} history");
            if input.trim().is_empty() {
                return Some(default_hint);
            }
            let analysis = analyze_command_input(input);
            if let Some(arg) = analysis.active_argument {
                let usage = usage_text(arg.spec.args);
                let tail = if arg.is_enum() {
                    arg.enum_values().join(" / ")
                } else {
                    match arg.arg.kind {
                        ArgKind::I32 => "integer".to_string(),
                        ArgKind::F32 => "number".to_string(),
                        ArgKind::String => "text".to_string(),
                    }
                };
                return Some(format!(
                    "{} {} | {}: {}",
                    arg.spec.name, usage, arg.arg.name, tail
                ));
            }
            if let Some(spec) = analysis.command_spec {
                let usage = usage_text(spec.args);
                return Some(if usage.is_empty() {
                    format!("{} | {}", spec.name, spec.title)
                } else {
                    format!("{} {} | {}", spec.name, usage, spec.title)
                });
            }
            Some(default_hint)
        }
        PaletteKind::Search => Some(format!(
            "{enter} search   {history} history   {select} matcher"
        )),
        PaletteKind::SearchResults => {
            if view.search.palette_entries().is_empty() {
                Some(
                    if view.search.is_in_progress() {
                        "Searching…"
                    } else {
                        "0 hits"
                    }
                    .to_string(),
                )
            } else {
                Some(format!("{enter} jump to page"))
            }
        }
        PaletteKind::History => Some(format!("{enter} jump to page")),
        PaletteKind::Outline => {
            if view.outline.entries().is_empty() {
                Some("No outline entries in this document".to_string())
            } else {
                Some(format!("{enter} jump to page"))
            }
        }
    }
}

fn key_hint(keymap: &Keymap, ctx: &KeyContext, cmd: CommandId, fallback: ShortcutKey) -> String {
    let seqs = keymap.keys_for_command_in(cmd, ctx);
    match seqs.into_iter().next() {
        Some(seq) => format_shortcut_alternatives_tight(&[seq]),
        None => format_shortcut_key(fallback),
    }
}

fn pair_hint(
    keymap: &Keymap,
    ctx: &KeyContext,
    first: CommandId,
    second: CommandId,
    fallback_a: ShortcutKey,
    fallback_b: ShortcutKey,
) -> String {
    let a = keymap
        .keys_for_command_in(first, ctx)
        .into_iter()
        .next()
        .unwrap_or_else(|| vec![fallback_a]);
    let b = keymap
        .keys_for_command_in(second, ctx)
        .into_iter()
        .next()
        .unwrap_or_else(|| vec![fallback_b]);
    format_shortcut_alternatives_tight(&[a, b])
}

// --- Command provider ---

fn list_commands(input: &str, view: &PaletteReadView<'_>) -> Vec<PaletteCandidate> {
    let analysis = analyze_command_input(input);
    if let Some(arg) = analysis.active_argument {
        if !arg.is_enum() {
            return Vec::new();
        }
        let mut candidates: Vec<PaletteCandidate> = arg
            .enum_values()
            .iter()
            .map(|value| PaletteCandidate {
                value: CandidateValue::CommandEnumArg(value),
                label: vec![PaletteTextPart::primary(*value)],
                detail: Vec::new(),
            })
            .collect();
        let q = arg.token.trim().to_ascii_lowercase();
        if !q.is_empty() {
            candidates.retain(|c| score_command_candidate(&q, c).is_some());
        }
        return candidates;
    }

    let search_active = view.search.is_active();
    let mut candidates: Vec<PaletteCandidate> = COMMAND_SPECS
        .iter()
        .filter(|spec| {
            spec.invocation == CommandInvocation::User
                && spec.target == CommandTarget::Any
                && (!spec.requires_search || search_active)
        })
        .map(command_candidate)
        .collect();

    let query = input.trim().to_ascii_lowercase();
    if !query.is_empty() {
        let mut scored: Vec<_> = candidates
            .into_iter()
            .filter_map(|c| score_command_candidate(&query, &c).map(|s| (c, s)))
            .collect();
        scored.sort_by(|(lc, ls), (rc, rs)| {
            rs.score
                .cmp(&ls.score)
                .then_with(|| ls.tie_len.cmp(&rs.tie_len))
                .then_with(|| command_match_key(&lc.value).cmp(&command_match_key(&rc.value)))
        });
        candidates = scored.into_iter().map(|(c, _)| c).collect();
    }
    candidates
}

fn submit_command(
    input: &str,
    view: &PaletteReadView<'_>,
    selected: Option<&PaletteCandidate>,
) -> AppResult<PaletteSubmitEffect> {
    let trimmed = input.trim();
    let search_active = view.search.is_active();
    let analysis = analyze_command_input(input);
    if let Some(candidate) = selected
        && let CandidateValue::CommandEnumArg(value) = candidate.value
        && let Some(arg) = analysis.active_argument
        && arg.is_enum()
    {
        let synthesized = apply_enum_completion(&analysis, value);
        let synth_trimmed = synthesized.trim();
        return Ok(
            match parse_user_command_text(synth_trimmed, search_active) {
                Ok(cmd) => PaletteSubmitEffect::Dispatch {
                    action: Action::Command(cmd),
                    history_record: Some(InputHistoryRecord::Command(synth_trimmed.to_string())),
                },
                Err(_) => PaletteSubmitEffect::Reopen {
                    kind: PaletteKind::Command,
                    options: PaletteOpenOptions::input(synthesized),
                },
            },
        );
    }

    let mut deferred_error = None;
    if !trimmed.is_empty() {
        match parse_user_command_text(trimmed, search_active) {
            Ok(cmd) => {
                return Ok(PaletteSubmitEffect::Dispatch {
                    action: Action::Command(cmd),
                    history_record: Some(InputHistoryRecord::Command(trimmed.to_string())),
                });
            }
            Err(err) if find_command_spec(first_token(trimmed)).is_some() => {
                deferred_error = Some(err);
            }
            Err(_) => {}
        }
    }

    if let Some(candidate) = selected
        && let CandidateValue::Command(spec) = candidate.value
    {
        if !spec.args.iter().any(|arg| arg.required) {
            if let Ok(cmd) = parse_user_command_text(spec.name, search_active) {
                return Ok(PaletteSubmitEffect::Dispatch {
                    action: Action::Command(cmd),
                    history_record: Some(InputHistoryRecord::Command(spec.name.to_string())),
                });
            }
        } else {
            return Ok(PaletteSubmitEffect::Reopen {
                kind: PaletteKind::Command,
                options: PaletteOpenOptions::input(format!("{} ", spec.name)),
            });
        }
    }

    if let Some(err) = deferred_error {
        return Err(err);
    }

    Ok(PaletteSubmitEffect::Reopen {
        kind: PaletteKind::Command,
        options: PaletteOpenOptions::input(input.to_string()),
    })
}

fn command_candidate(spec: &'static CommandSpec) -> PaletteCandidate {
    let usage = usage_text(spec.args);
    let mut label = vec![PaletteTextPart::primary(spec.name)];
    if !usage.is_empty() {
        label.push(PaletteTextPart::primary(" "));
        label.push(PaletteTextPart::secondary(usage));
    }
    PaletteCandidate {
        value: CandidateValue::Command(spec),
        label,
        detail: vec![PaletteTextPart::secondary(spec.title)],
    }
}

fn usage_text(args: &[ArgSpec]) -> String {
    args.iter()
        .map(|arg| {
            if arg.required {
                format!("<{}>", arg.name)
            } else {
                format!("[{}]", arg.name)
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone, Copy)]
struct ActiveArgument<'a> {
    spec: &'static CommandSpec,
    arg: ArgSpec,
    index: usize,
    token: &'a str,
}

impl ActiveArgument<'_> {
    fn is_enum(self) -> bool {
        matches!(self.arg.hint, ArgHint::Enum(_))
    }

    fn enum_values(self) -> &'static [&'static str] {
        match self.arg.hint {
            ArgHint::Enum(values) => values,
            ArgHint::None => &[],
        }
    }
}

struct CommandInputAnalysis<'a> {
    trimmed_input: &'a str,
    command_spec: Option<&'static CommandSpec>,
    active_argument: Option<ActiveArgument<'a>>,
}

fn analyze_command_input(input: &str) -> CommandInputAnalysis<'_> {
    let trimmed = input.trim_start();
    if trimmed.is_empty() {
        return CommandInputAnalysis {
            trimmed_input: trimmed,
            command_spec: None,
            active_argument: None,
        };
    }
    let Some(spec) = find_command_spec(first_token(trimmed)) else {
        return CommandInputAnalysis {
            trimmed_input: trimmed,
            command_spec: None,
            active_argument: None,
        };
    };
    let active_argument = trimmed.find(char::is_whitespace).and_then(|idx| {
        let args_text = trimmed[idx..].trim_start();
        let trailing_ws = trimmed.chars().last().is_some_and(char::is_whitespace);
        let tokens: Vec<&str> = args_text.split_whitespace().collect();
        let active_idx = if trailing_ws {
            tokens.len()
        } else {
            tokens.len().checked_sub(1)?
        };
        let arg = *spec.args.get(active_idx)?;
        let token = if trailing_ws {
            ""
        } else {
            tokens.get(active_idx).copied().unwrap_or("")
        };
        Some(ActiveArgument {
            spec,
            arg,
            index: active_idx,
            token,
        })
    });
    CommandInputAnalysis {
        trimmed_input: trimmed,
        command_spec: Some(spec),
        active_argument,
    }
}

fn apply_enum_completion(analysis: &CommandInputAnalysis<'_>, value: &str) -> String {
    let (Some(spec), Some(arg)) = (analysis.command_spec, analysis.active_argument) else {
        return format!("{value} ");
    };
    let mut parts = vec![spec.name];
    parts.extend(
        analysis
            .trimmed_input
            .split_whitespace()
            .skip(1)
            .take(arg.index),
    );
    parts.push(value);
    format!("{} ", parts.join(" "))
}

struct CandidateScore {
    score: i32,
    tie_len: usize,
}

fn command_match_key(value: &CandidateValue) -> Option<&'static str> {
    match value {
        CandidateValue::Command(spec) => Some(spec.name),
        CandidateValue::CommandEnumArg(value) => Some(value),
        _ => None,
    }
}

fn score_command_candidate(query: &str, candidate: &PaletteCandidate) -> Option<CandidateScore> {
    let key = command_match_key(&candidate.value)?.to_ascii_lowercase();
    let key_score = if key == query {
        10_000
    } else if key.starts_with(query) {
        9_000
    } else if key.split('-').any(|token| token.starts_with(query)) {
        8_000
    } else if acronym(&key).starts_with(query) {
        7_000
    } else if key.contains(query) {
        6_000
    } else if is_subsequence(query, &key) {
        5_000
    } else {
        0
    };
    let detail_text: String = candidate
        .detail
        .iter()
        .map(|part| part.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let text_score = if detail_text.starts_with(query) {
        800
    } else if detail_text.contains(query) {
        700
    } else {
        0
    };
    let score = key_score.max(text_score);
    (score > 0).then_some(CandidateScore {
        score,
        tie_len: key.len(),
    })
}

fn acronym(id: &str) -> String {
    id.split('-')
        .filter(|t| !t.is_empty())
        .filter_map(|t| t.chars().next())
        .collect()
}

fn is_subsequence(query: &str, text: &str) -> bool {
    let mut q = query.chars();
    let Some(mut target) = q.next() else {
        return true;
    };
    for ch in text.chars() {
        if ch == target {
            if let Some(next) = q.next() {
                target = next;
            } else {
                return true;
            }
        }
    }
    false
}

// --- Search providers ---

fn list_search_matchers() -> Vec<PaletteCandidate> {
    vec![
        PaletteCandidate {
            value: CandidateValue::SearchMatcher(SearchMatcherKind::ContainsInsensitive),
            label: vec![PaletteTextPart::primary("Contains (case insensitive)")],
            detail: Vec::new(),
        },
        PaletteCandidate {
            value: CandidateValue::SearchMatcher(SearchMatcherKind::ContainsSensitive),
            label: vec![PaletteTextPart::primary("Contains (case sensitive)")],
            detail: Vec::new(),
        },
    ]
}

fn submit_search(
    input: &str,
    selected: Option<&PaletteCandidate>,
) -> AppResult<PaletteSubmitEffect> {
    let matcher = match selected.map(|c| &c.value) {
        Some(CandidateValue::SearchMatcher(kind)) => *kind,
        _ => SearchMatcherKind::ContainsInsensitive,
    };
    let query = input.trim();
    if query.is_empty() {
        return Ok(PaletteSubmitEffect::Reopen {
            kind: PaletteKind::Search,
            options: PaletteOpenOptions {
                initial_matcher: Some(matcher),
                ..PaletteOpenOptions::default()
            },
        });
    }
    Ok(PaletteSubmitEffect::Dispatch {
        action: Action::SubmitSearch {
            query: query.to_string(),
            matcher,
        },
        history_record: Some(InputHistoryRecord::SearchQuery(query.to_string())),
    })
}

fn list_search_results(input: &str, view: &PaletteReadView<'_>) -> Vec<PaletteCandidate> {
    let entries = view.search.palette_entries();
    let query = input.trim().to_lowercase();
    if query.is_empty() {
        return entries
            .iter()
            .enumerate()
            .map(|(idx, e)| search_result_candidate(idx, e))
            .collect();
    }

    let mut index_matches = Vec::new();
    let mut snippet_matches = Vec::new();
    let mut page_matches = Vec::new();

    for (idx, entry) in entries.iter().enumerate() {
        let one_idx = idx + 1;
        let candidate = search_result_candidate(idx, entry);
        if one_idx.to_string().contains(&query) {
            index_matches.push(candidate);
        } else if entry.snippet.to_lowercase().contains(&query) {
            snippet_matches.push(candidate);
        } else if PaletteReadView::format_page_detail(entry.page).contains(&query)
            || entry.page.display().to_string().contains(&query)
        {
            page_matches.push(candidate);
        }
    }

    index_matches
        .into_iter()
        .chain(snippet_matches)
        .chain(page_matches)
        .collect()
}

fn search_result_candidate(index: usize, entry: &SearchPaletteEntry) -> PaletteCandidate {
    let display_idx = index + 1;
    let mut label = vec![PaletteTextPart::primary(format!("{display_idx}. "))];
    label.extend(snippet_parts(entry));
    PaletteCandidate {
        value: CandidateValue::SearchResult {
            index,
            page: entry.page,
        },
        label,
        detail: vec![PaletteTextPart::secondary(
            PaletteReadView::format_page_detail(entry.page),
        )],
    }
}

fn snippet_parts(entry: &SearchPaletteEntry) -> Vec<PaletteTextPart> {
    let snippet = entry.snippet.as_str();
    let (Some(start), Some(end)) = (entry.match_start, entry.match_end) else {
        return vec![PaletteTextPart::primary(snippet)];
    };
    if start >= end
        || end > snippet.len()
        || !snippet.is_char_boundary(start)
        || !snippet.is_char_boundary(end)
    {
        return vec![PaletteTextPart::primary(snippet)];
    }
    let mut parts = Vec::new();
    if start > 0 {
        parts.push(PaletteTextPart::secondary(&snippet[..start]));
    }
    parts.push(PaletteTextPart::highlight(&snippet[start..end]));
    if end < snippet.len() {
        parts.push(PaletteTextPart::secondary(&snippet[end..]));
    }
    parts
}

fn submit_search_result(selected: Option<&PaletteCandidate>) -> PaletteSubmitEffect {
    let Some(CandidateValue::SearchResult { page, .. }) = selected.map(|c| &c.value) else {
        return PaletteSubmitEffect::Close;
    };
    PaletteSubmitEffect::Dispatch {
        action: Action::JumpSearchResult { page: *page },
        history_record: None,
    }
}

// --- History provider ---

fn list_history(input: &str, view: &PaletteReadView<'_>) -> Vec<PaletteCandidate> {
    let entries = view.history.entries(view.viewport.page());
    let query = input.trim().to_lowercase();
    if query.is_empty() {
        return entries.iter().map(history_candidate).collect();
    }

    let mut idx_matches = Vec::new();
    let mut reason_matches = Vec::new();
    let mut page_matches = Vec::new();

    for entry in &entries {
        let candidate = history_candidate(entry);
        let reason_text = history_reason_text(entry);
        let page_text = PaletteReadView::format_page_detail(entry.page);
        if entry.display_index.to_string().contains(&query) {
            idx_matches.push(candidate);
        } else if reason_text.to_lowercase().contains(&query) {
            reason_matches.push(candidate);
        } else if page_text.to_lowercase().contains(&query) {
            page_matches.push(candidate);
        }
    }

    idx_matches
        .into_iter()
        .chain(reason_matches)
        .chain(page_matches)
        .collect()
}

fn history_candidate(entry: &HistoryViewEntry) -> PaletteCandidate {
    let value = if entry.is_current {
        CandidateValue::HistoryCurrent
    } else {
        CandidateValue::HistoryEntry(entry.entry_id)
    };
    let reason = history_reason_text(entry);
    PaletteCandidate {
        value,
        label: vec![PaletteTextPart::primary(format!(
            "{}  {reason}",
            entry.display_index
        ))],
        detail: vec![PaletteTextPart::secondary(
            PaletteReadView::format_page_detail(entry.page),
        )],
    }
}

fn history_reason_text(entry: &HistoryViewEntry) -> String {
    match &entry.label {
        HistoryLabel::Link(source) => {
            format!("link from {}", PaletteReadView::format_page_detail(*source))
        }
        HistoryLabel::Search(query) => format!("/{query}"),
        HistoryLabel::Outline(title) => format!("#{title}"),
        HistoryLabel::Goto(label) => (*label).to_string(),
        HistoryLabel::PageOnly => PaletteReadView::format_page_detail(entry.page),
    }
}

fn submit_history(selected: Option<&PaletteCandidate>) -> PaletteSubmitEffect {
    let Some(CandidateValue::HistoryEntry(entry_id)) = selected.map(|c| &c.value) else {
        return PaletteSubmitEffect::Close;
    };
    PaletteSubmitEffect::Dispatch {
        action: Action::JumpHistory {
            entry_id: *entry_id,
        },
        history_record: None,
    }
}

// --- Outline provider ---

fn list_outline(input: &str, view: &PaletteReadView<'_>) -> Vec<PaletteCandidate> {
    let entries = view.outline.entries();
    let query = input.trim().to_lowercase();
    if query.is_empty() {
        return entries
            .iter()
            .enumerate()
            .map(|(idx, e)| outline_candidate(idx, e))
            .collect();
    }

    let mut text_matches = Vec::new();
    let mut page_matches = Vec::new();
    for (idx, entry) in entries.iter().enumerate() {
        let candidate = outline_candidate(idx, entry);
        if entry.title.to_lowercase().contains(&query) {
            text_matches.push((entry.page, idx, candidate));
        } else if PaletteReadView::format_page_detail(entry.page)
            .to_lowercase()
            .contains(&query)
        {
            page_matches.push((entry.page, idx, candidate));
        }
    }
    text_matches.sort_by_key(|(page, idx, _)| (*page, *idx));
    page_matches.sort_by_key(|(page, idx, _)| (*page, *idx));
    text_matches
        .into_iter()
        .chain(page_matches)
        .map(|(_, _, c)| c)
        .collect()
}

fn outline_candidate(index: usize, entry: &OutlineEntry) -> PaletteCandidate {
    let indent = "  ".repeat(entry.depth);
    PaletteCandidate {
        value: CandidateValue::Outline {
            index,
            page: entry.page,
            title: entry.title.clone(),
        },
        label: vec![PaletteTextPart::primary(format!("{indent}{}", entry.title))],
        detail: vec![PaletteTextPart::secondary(
            PaletteReadView::format_page_detail(entry.page),
        )],
    }
}

fn submit_outline(selected: Option<&PaletteCandidate>) -> PaletteSubmitEffect {
    let Some(CandidateValue::Outline { page, title, .. }) = selected.map(|c| &c.value) else {
        return PaletteSubmitEffect::Close;
    };
    PaletteSubmitEffect::Dispatch {
        action: Action::JumpOutline {
            page: *page,
            title: title.clone(),
        },
        history_record: None,
    }
}

#[cfg(test)]
mod tests {
    use crate::command::PaletteKind;
    use crate::history::JumpHistory;
    use crate::keymap::Keymap;
    use crate::outline::OutlineCache;
    use crate::palette::PaletteReadView;
    use crate::search::SearchState;
    use crate::viewport::ViewportState;

    use super::{assistive_text, list, on_tab};

    #[test]
    fn command_enum_filter_returns_empty_on_unmatched_query_and_hints_show_context_pairs() {
        let viewport = ViewportState::default();
        let search = SearchState::default();
        let history = JumpHistory::default();
        let outline = OutlineCache::default();
        let keymap = Keymap::default();
        let view = PaletteReadView {
            page_count: 10,
            viewport: &viewport,
            search: &search,
            history: &history,
            outline: &outline,
            keymap: &keymap,
        };

        let matching = list(PaletteKind::Command, "layout-spread", &view);
        assert_eq!(matching.len(), 1);
        assert_eq!(
            on_tab(
                PaletteKind::Command,
                "layout-spread",
                &view,
                matching.first()
            )
            .as_deref(),
            Some("layout-spread ")
        );

        let enum_matching = list(PaletteKind::Command, "layout-spread lt", &view);
        assert_eq!(enum_matching.len(), 1);
        assert_eq!(
            on_tab(
                PaletteKind::Command,
                "layout-spread lt",
                &view,
                enum_matching.first()
            )
            .as_deref(),
            Some("layout-spread ltr ")
        );

        let unmatched = list(PaletteKind::Command, "layout-spread zzz", &view);
        assert!(unmatched.is_empty());

        let hint = assistive_text(PaletteKind::Command, "", &view, None).expect("command hint");
        assert!(hint.contains("<c-p>/<c-n> select"), "got: {hint}");
        assert!(hint.contains("<up>/<down> history"), "got: {hint}");
    }
}
