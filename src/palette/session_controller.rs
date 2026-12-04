use tui_input::{Input, InputRequest};

use crate::app::AppState;
use crate::error::AppResult;
use crate::extension::ExtensionUiSnapshot;
use crate::input::InputHistorySnapshot;

use super::candidate::{PaletteCandidate, PaletteCandidateId};
use super::effect::{PaletteSubmitEffect, PaletteTabEffect};
use super::kind::PaletteKind;
use super::provider::{PaletteAppSnapshot, PaletteContext};
use super::registry::provider;
use super::request::PaletteOpenOptions;
use super::view::{PaletteItemView, PaletteView};

#[derive(Debug)]
struct PaletteSession {
    kind: PaletteKind,
    title: String,
    input: Input,
    candidates: Vec<PaletteCandidate>,
    selected: usize,
    assistive_text: Option<String>,
    input_history: PaletteInputHistoryNavigator,
}

#[derive(Debug, Default)]
struct PaletteInputHistoryNavigator {
    snapshot: InputHistorySnapshot,
    cursor: Option<usize>,
    draft_input: Option<String>,
}

impl PaletteInputHistoryNavigator {
    fn new(snapshot: InputHistorySnapshot) -> Self {
        Self {
            snapshot,
            cursor: None,
            draft_input: None,
        }
    }

    fn clear_navigation(&mut self) {
        self.cursor = None;
        self.draft_input = None;
    }

    fn recall(&mut self, current_input: &str, older: bool) -> Option<String> {
        let entries = self.snapshot.entries();
        if entries.is_empty() {
            return None;
        }

        let next_cursor = if older {
            match self.cursor {
                Some(cursor) => Some(cursor.saturating_sub(1)),
                None => {
                    self.draft_input = Some(current_input.to_string());
                    Some(entries.len() - 1)
                }
            }
        } else {
            match self.cursor {
                Some(cursor) if cursor + 1 < entries.len() => Some(cursor + 1),
                Some(_) => None,
                None => return None,
            }
        };

        self.cursor = next_cursor;
        let next_value = next_cursor
            .map(|cursor| entries[cursor].clone())
            .or_else(|| self.draft_input.take())
            .unwrap_or_default();

        (next_value != current_input).then_some(next_value)
    }
}

#[derive(Default)]
pub struct PaletteSessionController {
    active: Option<PaletteSession>,
}

impl PaletteSessionController {
    pub fn open(
        &mut self,
        app: &AppState,
        extensions: &ExtensionUiSnapshot,
        kind: PaletteKind,
        options: PaletteOpenOptions,
        input_history: Option<InputHistorySnapshot>,
    ) -> AppResult<()> {
        let provider = provider(kind);

        let input = Input::new(options.initial_input.clone());
        let app = PaletteAppSnapshot::from(app);

        let ctx = PaletteContext {
            app,
            extensions,
            input: input.value(),
        };
        let title = provider.title(&ctx);
        let candidates = provider.list(&ctx)?;
        let selected =
            initial_selection_from_id(options.initial_selection_id.as_ref(), &candidates)
                .or_else(|| {
                    provider
                        .initial_selected_candidate(&ctx, &candidates)
                        .filter(|index| *index < candidates.len())
                })
                .unwrap_or(0);
        let selected_candidate = candidates.get(selected);
        let assistive_text = provider.assistive_text(&ctx, selected_candidate);

        self.active = Some(PaletteSession {
            kind,
            title,
            input,
            candidates,
            selected,
            assistive_text,
            input_history: PaletteInputHistoryNavigator::new(input_history.unwrap_or_default()),
        });
        Ok(())
    }

    #[cfg(test)]
    pub fn is_open(&self) -> bool {
        self.active.is_some()
    }

    pub fn active_kind(&self) -> Option<PaletteKind> {
        self.active.as_ref().map(|session| session.kind)
    }

    pub fn active_input_is_empty(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|session| session.input.value().is_empty())
    }

    pub fn close(&mut self) -> bool {
        self.active.take().is_some()
    }

    pub fn submit(
        &self,
        app: &AppState,
        extensions: &ExtensionUiSnapshot,
    ) -> AppResult<Option<PaletteSubmitEffect>> {
        let Some(session) = self.active.as_ref() else {
            return Ok(None);
        };

        let selected = selected_candidate(session);
        let provider = provider(session.kind);
        let app_snapshot = PaletteAppSnapshot::from(app);
        let ctx = PaletteContext {
            app: app_snapshot,
            extensions,
            input: session.input.value(),
        };
        provider.on_submit(&ctx, selected).map(Some)
    }

    pub fn complete(
        &mut self,
        app: &AppState,
        extensions: &ExtensionUiSnapshot,
    ) -> AppResult<bool> {
        let Some(session) = self.active.as_mut() else {
            return Ok(false);
        };

        let provider = provider(session.kind);
        let selected = selected_candidate(session);
        let previous_input = session.input.value().to_string();
        let app_snapshot = PaletteAppSnapshot::from(app);
        let ctx = PaletteContext {
            app: app_snapshot,
            extensions,
            input: session.input.value(),
        };
        match provider.on_tab(&ctx, selected)? {
            PaletteTabEffect::Noop => return Ok(false),
            PaletteTabEffect::SetInput {
                value,
                move_cursor_to_end,
            } => {
                let cursor = if move_cursor_to_end {
                    value.chars().count()
                } else {
                    session.input.cursor().min(value.chars().count())
                };
                if session.input.value() == value && session.input.cursor() == cursor {
                    return Ok(false);
                }
                session.input_history.clear_navigation();
                session.input = Input::new(value).with_cursor(cursor);
            }
        }
        self.rebuild(app, extensions, Some(previous_input.as_str()))?;
        Ok(true)
    }

    pub fn select_previous(&mut self) -> bool {
        let previous = self.active.as_ref().map(|session| session.selected);
        self.select_prev();
        self.active.as_ref().map(|session| session.selected) != previous
    }

    pub fn select_next_item(&mut self) -> bool {
        let previous = self.active.as_ref().map(|session| session.selected);
        self.select_next();
        self.active.as_ref().map(|session| session.selected) != previous
    }

    pub fn recall_history(
        &mut self,
        app: &AppState,
        extensions: &ExtensionUiSnapshot,
        older: bool,
    ) -> AppResult<bool> {
        let Some(session) = self.active.as_ref() else {
            return Ok(false);
        };
        if !session.kind.supports_input_history() {
            return Ok(false);
        }
        let previous_input = session.input.value().to_string();
        let changed = self.recall_input_history(older);
        if changed {
            self.rebuild(app, extensions, Some(previous_input.as_str()))?;
        }
        Ok(changed)
    }

    pub fn insert_text(
        &mut self,
        app: &AppState,
        extensions: &ExtensionUiSnapshot,
        text: &str,
    ) -> AppResult<bool> {
        self.apply_text_requests(app, extensions, text.chars().map(InputRequest::InsertChar))
    }

    pub fn edit_input(
        &mut self,
        app: &AppState,
        extensions: &ExtensionUiSnapshot,
        request: InputRequest,
    ) -> AppResult<bool> {
        self.apply_text_request(app, extensions, request)
    }

    pub fn view(&self) -> Option<PaletteView> {
        let session = self.active.as_ref()?;
        let mut items = Vec::new();
        for (index, candidate) in session.candidates.iter().enumerate() {
            items.push(PaletteItemView {
                label: candidate.label().to_vec(),
                detail: candidate.detail().to_vec(),
                selected: index == session.selected,
            });
        }
        Some(PaletteView {
            title: session.title.clone(),
            kind: session.kind,
            input: session.input.value().to_string(),
            cursor: session.input.visual_cursor(),
            assistive_text: session.assistive_text.clone(),
            selected_idx: (!items.is_empty()).then_some(session.selected),
            items,
        })
    }

    fn rebuild(
        &mut self,
        app: &AppState,
        extensions: &ExtensionUiSnapshot,
        previous_input: Option<&str>,
    ) -> AppResult<()> {
        let Some(existing) = self.active.as_ref() else {
            return Ok(());
        };
        let kind = existing.kind;
        let input_text = existing.input.value().to_string();
        let current_selected = existing.selected;

        let provider = provider(kind);
        let app = PaletteAppSnapshot::from(app);
        let ctx = PaletteContext {
            app,
            extensions,
            input: &input_text,
        };

        let title = provider.title(&ctx);
        let candidates = provider.list(&ctx)?;
        let input_changed = previous_input.is_some_and(|input| input != input_text);
        let reset_selection = input_changed && provider.reset_selection_on_input_change();
        let selected = if reset_selection {
            0
        } else {
            current_selected.min(candidates.len().saturating_sub(1))
        };
        let selected_candidate = candidates.get(selected);
        let assistive_text = provider.assistive_text(&ctx, selected_candidate);

        let Some(session) = self.active.as_mut() else {
            return Ok(());
        };
        session.title = title;
        session.candidates = candidates;
        session.selected = selected;
        session.assistive_text = assistive_text;
        Ok(())
    }

    fn select_prev(&mut self) {
        let Some(session) = self.active.as_mut() else {
            return;
        };
        if session.candidates.is_empty() {
            session.selected = 0;
            return;
        }
        if session.selected > 0 {
            session.selected -= 1;
        }
    }

    fn select_next(&mut self) {
        let Some(session) = self.active.as_mut() else {
            return;
        };
        if session.candidates.is_empty() {
            session.selected = 0;
            return;
        }
        if session.selected + 1 < session.candidates.len() {
            session.selected += 1;
        }
    }

    fn recall_input_history(&mut self, older: bool) -> bool {
        let Some(session) = self.active.as_mut() else {
            return false;
        };
        let Some(next_value) = session.input_history.recall(session.input.value(), older) else {
            return false;
        };
        session.input = Input::new(next_value);
        true
    }

    fn apply_text_request(
        &mut self,
        app: &AppState,
        extensions: &ExtensionUiSnapshot,
        request: InputRequest,
    ) -> AppResult<bool> {
        self.apply_text_requests(app, extensions, [request])
    }

    fn apply_text_requests<I>(
        &mut self,
        app: &AppState,
        extensions: &ExtensionUiSnapshot,
        requests: I,
    ) -> AppResult<bool>
    where
        I: IntoIterator<Item = InputRequest>,
    {
        let Some(session) = self.active.as_mut() else {
            return Ok(false);
        };

        let previous_input = session.input.value().to_string();
        let mut changed = false;
        let mut value_changed = false;
        for request in requests {
            if let Some(state_changed) = session.input.handle(request) {
                changed = true;
                value_changed |= state_changed.value;
            }
        }
        if !changed {
            return Ok(false);
        }
        if value_changed {
            session.input_history.clear_navigation();
            self.rebuild(app, extensions, Some(previous_input.as_str()))?;
        }
        Ok(true)
    }
}

fn selected_candidate(session: &PaletteSession) -> Option<&PaletteCandidate> {
    session.candidates.get(session.selected)
}

fn initial_selection_from_id(
    id: Option<&PaletteCandidateId>,
    candidates: &[PaletteCandidate],
) -> Option<usize> {
    let id = id?;
    candidates.iter().position(|candidate| candidate.id() == id)
}

#[cfg(test)]
mod tests {
    use tui_input::InputRequest;

    use crate::{app::AppState, extension::ExtensionUiSnapshot, palette::PaletteKind};

    use super::{
        PaletteInputHistoryNavigator, PaletteSession, PaletteSessionController,
        initial_selection_from_id, selected_candidate,
    };
    use crate::palette::row::PaletteRow;

    #[test]
    fn view_and_selection_follow_candidate_order() {
        let candidates = ["c", "a", "b"]
            .map(|id| {
                PaletteRow::new(id)
                    .label_matchable_text(id)
                    .into_candidate()
            })
            .to_vec();
        let mut controller = PaletteSessionController {
            active: Some(PaletteSession {
                kind: PaletteKind::Search,
                title: "Candidates".to_string(),
                input: tui_input::Input::default(),
                candidates,
                selected: 0,
                assistive_text: None,
                input_history: PaletteInputHistoryNavigator::default(),
            }),
        };

        assert!(!controller.select_previous());
        for (index, id) in ["c", "a", "b"].into_iter().enumerate() {
            let view = controller.view().expect("session should be open");
            let labels: Vec<_> = view
                .items
                .iter()
                .map(|item| item.label[0].text.as_str())
                .collect();
            assert_eq!(labels, ["c", "a", "b"]);
            assert_eq!(view.selected_idx, Some(index));
            for (item_index, item) in view.items.iter().enumerate() {
                assert_eq!(item.selected, item_index == index);
            }
            assert_eq!(
                selected_candidate(controller.active.as_ref().unwrap())
                    .unwrap()
                    .id()
                    .as_str(),
                id
            );
            assert_eq!(controller.select_next_item(), index < 2);
        }
        assert!(controller.select_previous());
        assert_eq!(controller.view().unwrap().selected_idx, Some(1));
    }

    #[test]
    fn initial_selection_id_resolves_in_candidate_order() {
        let candidates = ["c", "a", "b"].map(|id| PaletteRow::new(id).into_candidate());
        for (index, candidate) in candidates.iter().enumerate() {
            assert_eq!(
                initial_selection_from_id(Some(candidate.id()), &candidates),
                Some(index)
            );
        }
        assert_eq!(initial_selection_from_id(None, &candidates), None);
        assert_eq!(
            initial_selection_from_id(Some(&"missing".into()), &candidates),
            None
        );
        assert_eq!(initial_selection_from_id(Some(&"a".into()), &[]), None);
    }

    #[test]
    fn operations_without_active_session_report_noop() {
        let mut session = PaletteSessionController::default();
        let app = AppState::default();
        let extensions = ExtensionUiSnapshot::default();

        assert!(!session.is_open());
        assert_eq!(session.active_kind(), None);
        assert!(!session.active_input_is_empty());
        assert!(!session.close());
        assert!(!session.select_previous());
        assert!(!session.select_next_item());
        assert!(
            !session
                .complete(&app, &extensions)
                .expect("completion without active session should succeed")
        );
        assert!(
            !session
                .recall_history(&app, &extensions, true)
                .expect("history recall without active session should succeed")
        );
        assert!(
            !session
                .insert_text(&app, &extensions, "x")
                .expect("text insert without active session should succeed")
        );
        assert!(
            !session
                .edit_input(&app, &extensions, InputRequest::GoToPrevChar)
                .expect("input edit without active session should succeed")
        );
        assert!(
            session
                .submit(&app, &extensions)
                .expect("submit without active session should succeed")
                .is_none()
        );
        assert!(session.view().is_none());
    }

    #[test]
    fn common_selection_operations_report_noop_at_boundaries() {
        let mut session = PaletteSessionController::default();
        let app = AppState::default();
        let extensions = ExtensionUiSnapshot::default();

        session
            .open(
                &app,
                &extensions,
                PaletteKind::Search,
                crate::palette::PaletteOpenOptions::default(),
                None,
            )
            .expect("search palette should open");

        assert!(!session.select_previous());
        assert!(
            !session
                .complete(&app, &extensions)
                .expect("no-op completion should succeed")
        );
        assert!(
            !session
                .edit_input(&app, &extensions, InputRequest::GoToPrevChar)
                .expect("no-op cursor movement should succeed")
        );
    }

    #[test]
    fn view_reports_no_selection_when_provider_has_no_candidates() {
        let mut session = PaletteSessionController::default();
        let app = AppState::default();
        let extensions = ExtensionUiSnapshot::default();

        session
            .open(
                &app,
                &extensions,
                PaletteKind::SearchResults,
                crate::palette::PaletteOpenOptions::default(),
                None,
            )
            .expect("search results palette should open");

        let view = session.view().expect("palette should be visible");
        assert!(view.items.is_empty());
        assert_eq!(view.selected_idx, None);
        assert!(!session.select_previous());
        assert!(!session.select_next_item());
        assert!(selected_candidate(session.active.as_ref().unwrap()).is_none());
    }
}
