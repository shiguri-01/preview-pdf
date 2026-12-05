use crate::pdf::{TextGlyph, TextPage};

use super::SearchMatcherKind;
use super::highlight::merge_text_glyph_rects;
use super::state::SearchOccurrence;

pub fn prepare_query(raw_query: &str, kind: SearchMatcherKind) -> String {
    let case_sensitive = kind == SearchMatcherKind::ContainsSensitive;
    normalize_text_for_search(raw_query.trim(), case_sensitive, false)
}

pub fn locate_page_matches(
    page: &TextPage,
    prepared_query: &str,
    kind: SearchMatcherKind,
) -> (Vec<SearchOccurrence>, bool) {
    let case_sensitive = kind == SearchMatcherKind::ContainsSensitive;
    let mut occurrences = locate_occurrences(&page.glyphs, prepared_query, case_sensitive);
    let mut highlight_unavailable = false;
    for occurrence in &mut occurrences {
        if occurrence_highlight_unavailable(occurrence, &page.glyphs) {
            highlight_unavailable = true;
        }
        apply_hit_snippet(occurrence, &page.glyphs);
    }
    (occurrences, highlight_unavailable)
}

pub(crate) fn locate_occurrences(
    glyphs: &[TextGlyph],
    prepared_query: &str,
    case_sensitive: bool,
) -> Vec<SearchOccurrence> {
    let direct = locate_occurrences_with_strategy(glyphs, prepared_query, case_sensitive, false);
    if !direct.is_empty() {
        return direct;
    }

    locate_occurrences_with_strategy(glyphs, prepared_query, case_sensitive, true)
}

fn occurrence_highlight_unavailable(occurrence: &SearchOccurrence, glyphs: &[TextGlyph]) -> bool {
    if occurrence.rects.is_empty() {
        return true;
    }
    let Some(slice) = glyphs.get(occurrence.match_start..=occurrence.match_end) else {
        return true;
    };
    slice
        .iter()
        .any(|glyph| !glyph.ch.is_whitespace() && glyph.bbox.is_none())
}

fn apply_hit_snippet(occurrence: &mut SearchOccurrence, glyphs: &[TextGlyph]) {
    let snippet = build_hit_snippet(glyphs, occurrence.match_start, occurrence.match_end);
    occurrence.snippet = snippet.text;
    occurrence.snippet_match_start = snippet.match_start;
    occurrence.snippet_match_end = snippet.match_end;
}

struct SnippetPresentation {
    text: String,
    match_start: Option<usize>,
    match_end: Option<usize>,
}

fn build_hit_snippet(
    glyphs: &[TextGlyph],
    match_start: usize,
    match_end: usize,
) -> SnippetPresentation {
    const CONTEXT_CHARS: usize = 16;

    if glyphs.is_empty() || match_start >= glyphs.len() || match_end < match_start {
        return SnippetPresentation {
            text: String::new(),
            match_start: None,
            match_end: None,
        };
    }

    let match_end = match_end.min(glyphs.len() - 1);
    let context_start = match_start.saturating_sub(CONTEXT_CHARS);
    let context_end = match_end
        .saturating_add(CONTEXT_CHARS)
        .saturating_add(1)
        .min(glyphs.len());

    let normalize_char = |ch: char| -> char {
        if ch.is_whitespace() || ch.is_control() {
            ' '
        } else {
            ch
        }
    };
    let before: String = glyphs[context_start..match_start]
        .iter()
        .map(|glyph| normalize_char(glyph.ch))
        .collect();
    let matched: String = glyphs[match_start..=match_end]
        .iter()
        .map(|glyph| normalize_char(glyph.ch))
        .collect();
    let after: String = glyphs[match_end + 1..context_end]
        .iter()
        .map(|glyph| normalize_char(glyph.ch))
        .collect();

    let mut snippet = String::new();
    if context_start > 0 {
        snippet.push('…');
    }
    snippet.push_str(&before);
    let snip_start = (!matched.is_empty()).then_some(snippet.len());
    snippet.push_str(&matched);
    let snip_end = (!matched.is_empty()).then_some(snippet.len());
    snippet.push_str(&after);
    if context_end < glyphs.len() {
        snippet.push('…');
    }

    SnippetPresentation {
        text: snippet,
        match_start: snip_start,
        match_end: snip_end,
    }
}

fn locate_occurrences_with_strategy(
    glyphs: &[TextGlyph],
    prepared_query: &str,
    case_sensitive: bool,
    ignore_whitespace: bool,
) -> Vec<SearchOccurrence> {
    if prepared_query.is_empty() {
        return Vec::new();
    }

    let (search_text, char_map) =
        normalize_glyphs_for_search(glyphs, case_sensitive, ignore_whitespace);
    if search_text.is_empty() {
        return Vec::new();
    }

    let query_text = normalize_text_for_search(prepared_query, true, ignore_whitespace);
    if query_text.is_empty() || query_text.len() > search_text.len() {
        return Vec::new();
    }

    let char_byte_offsets: Vec<usize> = search_text
        .char_indices()
        .map(|(offset, _)| offset)
        .collect();
    let query_char_len = query_text.chars().count();
    if query_char_len == 0 || query_char_len > char_map.len() {
        return Vec::new();
    }

    let mut occurrences = Vec::new();
    let mut cursor_byte = 0;
    while cursor_byte <= search_text.len() {
        let Some(relative_match_byte) = search_text[cursor_byte..].find(&query_text) else {
            break;
        };
        let match_byte = cursor_byte + relative_match_byte;
        let match_char_start = char_byte_offsets
            .binary_search(&match_byte)
            .expect("str::find returned a non-character-boundary offset");
        let glyph_start = char_map[match_char_start];
        let glyph_end = char_map[match_char_start + query_char_len - 1];
        let rects = merge_text_glyph_rects(&glyphs[glyph_start..=glyph_end]);
        occurrences.push(SearchOccurrence {
            match_start: glyph_start,
            match_end: glyph_end,
            rects,
            snippet: String::new(),
            snippet_match_start: None,
            snippet_match_end: None,
        });
        cursor_byte = match_byte + query_text.len();
    }

    occurrences
}

fn normalize_glyphs_for_search(
    glyphs: &[TextGlyph],
    case_sensitive: bool,
    ignore_whitespace: bool,
) -> (String, Vec<usize>) {
    let mut search_text = String::new();
    let mut char_map = Vec::new();

    for (glyph_index, glyph) in glyphs.iter().enumerate() {
        if ignore_whitespace && glyph.ch.is_whitespace() {
            continue;
        }
        push_normalized_chars(glyph.ch, case_sensitive, |normalized| {
            if !ignore_whitespace || !normalized.is_whitespace() {
                search_text.push(normalized);
                char_map.push(glyph_index);
            }
        });
    }

    (search_text, char_map)
}

fn push_normalized_chars(ch: char, case_sensitive: bool, mut push: impl FnMut(char)) {
    if case_sensitive {
        push(ch);
    } else {
        for normalized in ch.to_lowercase() {
            push(normalized);
        }
    }
}

fn normalize_text_for_search(text: &str, case_sensitive: bool, ignore_whitespace: bool) -> String {
    let mut normalized_text = String::with_capacity(text.len());
    for ch in text.chars() {
        if ignore_whitespace && ch.is_whitespace() {
            continue;
        }
        push_normalized_chars(ch, case_sensitive, |normalized| {
            if !ignore_whitespace || !normalized.is_whitespace() {
                normalized_text.push(normalized);
            }
        });
    }
    normalized_text
}

#[cfg(test)]
mod tests {
    use crate::pdf::{PdfRect, TextGlyph};

    use super::{apply_hit_snippet, locate_occurrences, normalize_text_for_search};
    use crate::search::state::SearchOccurrence;

    #[test]
    fn locate_occurrences_prefers_direct_then_whitespace_insensitive_fallback() {
        let glyphs = vec![
            glyph('f', 10.0, 20.0, 18.0, 32.0),
            glyph('o', 20.0, 20.0, 28.0, 32.0),
            glyph('o', 30.0, 20.0, 38.0, 32.0),
            glyph('b', 40.0, 20.0, 48.0, 32.0),
            glyph('a', 50.0, 20.0, 58.0, 32.0),
            glyph('r', 60.0, 20.0, 68.0, 32.0),
        ];

        let occs = locate_occurrences(&glyphs, "foo bar", false);
        assert_eq!(occs.len(), 1);
        assert_eq!(occs[0].match_start, 0);
        assert_eq!(occs[0].match_end, 5);

        let multiline = vec![
            glyph('a', 10.0, 20.0, 18.0, 32.0),
            glyph('\n', 18.0, 20.0, 20.0, 32.0),
            glyph('b', 20.0, 20.0, 28.0, 32.0),
            glyph('\t', 28.0, 20.0, 32.0, 32.0),
            glyph('c', 32.0, 20.0, 40.0, 32.0),
        ];
        let mut occ = SearchOccurrence {
            match_start: 2,
            match_end: 2,
            rects: Vec::new(),
            snippet: String::new(),
            snippet_match_start: None,
            snippet_match_end: None,
        };
        apply_hit_snippet(&mut occ, &multiline);
        assert_eq!(occ.snippet, "a b c");
        assert!(!occ.snippet.contains('\n') && !occ.snippet.contains('\t'));
    }

    #[test]
    fn normalize_and_snippet_handle_unicode_case_expansion() {
        assert_eq!(normalize_text_for_search("İ", false, false), "i\u{307}");
        let glyphs = vec![
            glyph('İ', 10.0, 20.0, 18.0, 32.0),
            glyph('x', 20.0, 20.0, 28.0, 32.0),
        ];
        let mut occurrence = SearchOccurrence {
            match_start: 0,
            match_end: 0,
            rects: vec![PdfRect {
                x0: 10.0,
                y0: 20.0,
                x1: 18.0,
                y1: 32.0,
            }],
            snippet: String::new(),
            snippet_match_start: None,
            snippet_match_end: None,
        };
        apply_hit_snippet(&mut occurrence, &glyphs);
        assert_eq!(occurrence.snippet, "İx");
        assert_eq!(occurrence.snippet_match_start, Some(0));
        assert_eq!(occurrence.snippet_match_end, Some('İ'.len_utf8()));
    }

    fn glyph(ch: char, x0: f32, y0: f32, x1: f32, y1: f32) -> TextGlyph {
        TextGlyph {
            ch,
            bbox: Some(PdfRect { x0, y0, x1, y1 }),
        }
    }
}
