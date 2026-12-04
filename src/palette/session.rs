use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tui_input::{Input, InputRequest};

use crate::command::{PaletteKind, PaletteOpenOptions};
use crate::error::AppResult;

use super::providers;
use super::{PaletteCandidate, PaletteItemView, PaletteReadView, PaletteSubmitEffect, PaletteView};

#[derive(Debug)]
pub struct PaletteSession {
    kind: PaletteKind,
    title: String,
    input: Input,
    candidates: Vec<PaletteCandidate>,
    selected_idx: usize,
    assistive_text: Option<String>,
    history_entries: Vec<String>,
    history_cursor: Option<usize>,
    draft_input: String,
    synced_revision: u64,
}

impl PaletteSession {
    pub fn open(
        kind: PaletteKind,
        options: PaletteOpenOptions,
        history_entries: Vec<String>,
        view: &PaletteReadView<'_>,
        current_revision: u64,
    ) -> AppResult<Self> {
        let input = Input::new(options.initial_input);
        let mut session = Self {
            kind,
            title: providers::title(kind),
            input,
            candidates: Vec::new(),
            selected_idx: 0,
            assistive_text: None,
            history_entries,
            history_cursor: None,
            draft_input: String::new(),
            synced_revision: current_revision,
        };
        session.rebuild(view, options.initial_selection_id.as_deref(), true)?;
        Ok(session)
    }

    pub fn kind(&self) -> PaletteKind {
        self.kind
    }

    pub fn input_empty(&self) -> bool {
        self.input.value().is_empty()
    }

    pub fn sync_if_stale(&mut self, view: &PaletteReadView<'_>, current_revision: u64) -> bool {
        if self.synced_revision == current_revision {
            return false;
        }
        self.synced_revision = current_revision;
        let selected_id = self.selected_candidate().map(|c| c.id.clone());
        let _ = self.rebuild(view, selected_id.as_deref(), false);
        true
    }

    pub fn handle_text_key(&mut self, key: KeyEvent, view: &PaletteReadView<'_>) -> bool {
        let Some(req) = key_to_input_request(key) else {
            return false;
        };
        let previous = self.input.value().to_string();
        let previous_cursor = self.input.cursor();
        let _ = self.input.handle(req);
        let changed = self.input.value() != previous || self.input.cursor() != previous_cursor;
        if self.input.value() != previous {
            self.history_cursor = None;
            let reset = providers::reset_selection_on_input_change(self.kind);
            let selected_id = (!reset)
                .then(|| self.selected_candidate().map(|c| c.id.clone()))
                .flatten();
            let _ = self.rebuild(view, selected_id.as_deref(), false);
        }
        changed
    }

    pub fn select_next(&mut self, view: &PaletteReadView<'_>) -> bool {
        if self.candidates.is_empty() {
            return false;
        }
        let next = (self.selected_idx + 1) % self.candidates.len();
        if next == self.selected_idx {
            return false;
        }
        self.selected_idx = next;
        self.assistive_text = providers::assistive_text(
            self.kind,
            self.input.value(),
            view,
            self.selected_candidate(),
        );
        true
    }

    pub fn select_prev(&mut self, view: &PaletteReadView<'_>) -> bool {
        if self.candidates.is_empty() {
            return false;
        }
        let prev = if self.selected_idx == 0 {
            self.candidates.len() - 1
        } else {
            self.selected_idx - 1
        };
        if prev == self.selected_idx {
            return false;
        }
        self.selected_idx = prev;
        self.assistive_text = providers::assistive_text(
            self.kind,
            self.input.value(),
            view,
            self.selected_candidate(),
        );
        true
    }

    pub fn complete(&mut self, view: &PaletteReadView<'_>) -> bool {
        let Some(new_value) = providers::on_tab(
            self.kind,
            self.input.value(),
            view,
            self.selected_candidate(),
        ) else {
            return false;
        };
        if self.input.value() == new_value {
            return false;
        }
        self.history_cursor = None;
        self.input = Input::new(new_value);
        let _ = self.rebuild(view, None, false);
        true
    }

    pub fn recall_history(&mut self, older: bool, view: &PaletteReadView<'_>) -> bool {
        if self.history_entries.is_empty() {
            return false;
        }
        let new_value = if older {
            match self.history_cursor {
                None => {
                    self.draft_input = self.input.value().to_string();
                    let idx = self.history_entries.len() - 1;
                    self.history_cursor = Some(idx);
                    self.history_entries[idx].clone()
                }
                Some(0) => return false,
                Some(idx) => {
                    let next = idx - 1;
                    self.history_cursor = Some(next);
                    self.history_entries[next].clone()
                }
            }
        } else {
            match self.history_cursor {
                None => return false,
                Some(idx) if idx + 1 < self.history_entries.len() => {
                    let next = idx + 1;
                    self.history_cursor = Some(next);
                    self.history_entries[next].clone()
                }
                Some(_) => {
                    self.history_cursor = None;
                    std::mem::take(&mut self.draft_input)
                }
            }
        };

        self.input = Input::new(new_value);
        let reset = providers::reset_selection_on_input_change(self.kind);
        let selected_id = (!reset)
            .then(|| self.selected_candidate().map(|c| c.id.clone()))
            .flatten();
        let _ = self.rebuild(view, selected_id.as_deref(), false);
        true
    }

    pub fn submit(&self, view: &PaletteReadView<'_>) -> AppResult<PaletteSubmitEffect> {
        providers::on_submit(
            self.kind,
            self.input.value(),
            view,
            self.selected_candidate(),
        )
    }

    pub fn view(&self) -> PaletteView {
        let selected_idx = (!self.candidates.is_empty()).then_some(self.selected_idx);
        let items = self
            .candidates
            .iter()
            .map(|c| PaletteItemView {
                label: c.label.clone(),
                detail: c.detail.clone(),
            })
            .collect();
        PaletteView {
            title: self.title.clone(),
            input: self.input.value().to_string(),
            cursor: self.input.visual_cursor(),
            assistive_text: self.assistive_text.clone(),
            items,
            selected_idx,
        }
    }

    fn selected_candidate(&self) -> Option<&PaletteCandidate> {
        self.candidates.get(self.selected_idx)
    }

    fn rebuild(
        &mut self,
        view: &PaletteReadView<'_>,
        preferred_id: Option<&str>,
        initial_open: bool,
    ) -> AppResult<()> {
        self.candidates = providers::list(self.kind, self.input.value(), view)?;
        self.selected_idx = if self.candidates.is_empty() {
            0
        } else if let Some(id) = preferred_id
            && let Some(idx) = self.candidates.iter().position(|c| c.id == id)
        {
            idx
        } else if initial_open
            && let Some(idx) = providers::initial_selected_idx(self.kind, view, &self.candidates)
        {
            idx
        } else {
            0
        };
        self.assistive_text = providers::assistive_text(
            self.kind,
            self.input.value(),
            view,
            self.selected_candidate(),
        );
        Ok(())
    }
}

fn key_to_input_request(key: KeyEvent) -> Option<InputRequest> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let none = !ctrl && !alt;

    match key.code {
        KeyCode::Backspace if alt => Some(InputRequest::DeletePrevWord),
        KeyCode::Backspace if !ctrl => Some(InputRequest::DeletePrevChar),
        KeyCode::Char('h') if ctrl => Some(InputRequest::DeletePrevChar),
        KeyCode::Delete if ctrl => Some(InputRequest::DeleteNextWord),
        KeyCode::Delete if none => Some(InputRequest::DeleteNextChar),
        KeyCode::Left if ctrl => Some(InputRequest::GoToPrevWord),
        KeyCode::Left if none => Some(InputRequest::GoToPrevChar),
        KeyCode::Right if ctrl => Some(InputRequest::GoToNextWord),
        KeyCode::Right if none => Some(InputRequest::GoToNextChar),
        KeyCode::Home if none => Some(InputRequest::GoToStart),
        KeyCode::End if none => Some(InputRequest::GoToEnd),
        KeyCode::Char('a') if ctrl => Some(InputRequest::GoToStart),
        KeyCode::Char('e') if ctrl => Some(InputRequest::GoToEnd),
        KeyCode::Char('b') if ctrl => Some(InputRequest::GoToPrevChar),
        KeyCode::Char('f') if ctrl => Some(InputRequest::GoToNextChar),
        KeyCode::Char('b') if alt => Some(InputRequest::GoToPrevWord),
        KeyCode::Char('f') if alt => Some(InputRequest::GoToNextWord),
        KeyCode::Char('w') if ctrl => Some(InputRequest::DeletePrevWord),
        KeyCode::Char('d') if alt => Some(InputRequest::DeleteNextWord),
        KeyCode::Char('u') if ctrl => Some(InputRequest::DeleteLine),
        KeyCode::Char('k') if ctrl => Some(InputRequest::DeleteTillEnd),
        KeyCode::Char('y') if ctrl => Some(InputRequest::Yank),
        KeyCode::Char(ch) if !ctrl && !alt => Some(InputRequest::InsertChar(ch)),
        _ => None,
    }
}
