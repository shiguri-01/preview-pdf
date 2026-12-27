use super::destination::{destination_index, resolve_link_page};
use hayro::hayro_syntax::{
    Pdf,
    object::{
        Array, Dict, MaybeRef, Name, Object,
        dict::keys::{A, ANNOTS, F, RECT, S, SUBTYPE, URI},
    },
};

const HIDDEN: i32 = 1 << 1;
const NO_VIEW: i32 = 1 << 5;

pub(super) fn links(pdf: &Pdf, page: usize) -> Vec<super::Link> {
    use super::{Link, LinkTarget, PdfRect};
    use hayro::hayro_interpret::util::TransformExt;

    let Some(page) = pdf.pages().get(page) else {
        return vec![];
    };
    let Some(annotations) = page.raw().get::<Array<'_>>(ANNOTS) else {
        return vec![];
    };
    let xref = pdf.xref();
    let Some(root) = xref.get::<Dict<'_>>(xref.root_id()) else {
        return vec![];
    };
    let mut index = None;
    let transform = page.initial_transform(true).to_kurbo();
    annotations
        .raw_iter()
        .filter_map(|entry| {
            // Resolve each annotation independently so a missing object cannot end iteration.
            let item = match entry {
                MaybeRef::Ref(id) => xref.get::<Dict<'_>>(id.into())?,
                MaybeRef::NotRef(Object::Dict(dict)) => dict,
                _ => return None,
            };
            if item.get::<Name<'_>>(SUBTYPE)?.as_str() != "Link" {
                return None;
            }
            let flags = item.get::<i32>(F).unwrap_or_default();
            if flags & (HIDDEN | NO_VIEW) != 0 {
                return None;
            }
            let bounds = item.get::<Array<'_>>(RECT)?;
            let mut coords = bounds.iter::<f32>().map(f64::from);
            let rect = transform.transform_rect_bbox(
                kurbo::Rect::new(
                    coords.next()?,
                    coords.next()?,
                    coords.next()?,
                    coords.next()?,
                )
                .abs(),
            );
            let target = if let Some(action) = item.get::<Dict<'_>>(A)
                && action.get::<Name<'_>>(S)?.as_str() == "URI"
            {
                let uri = action.get::<hayro::hayro_syntax::object::String<'_>>(URI)?;
                let url = std::str::from_utf8(uri.as_bytes()).ok()?;
                if !(url.starts_with("https://") || url.starts_with("http://"))
                    || url.chars().any(char::is_control)
                {
                    return None;
                }
                LinkTarget::Url(url.to_owned())
            } else {
                let (pages, names) =
                    index.get_or_insert_with(|| destination_index(pdf, root.clone()));
                LinkTarget::Page(resolve_link_page(&item, xref, pages, names)?)
            };
            Some(Link {
                rect: PdfRect {
                    x0: rect.x0 as f32,
                    y0: rect.y0 as f32,
                    x1: rect.x1 as f32,
                    y1: rect.y1 as f32,
                },
                target,
            })
        })
        .collect()
}
impl super::PdfDocument {
    pub fn link_text(&self, page: usize, r: super::PdfRect) -> String {
        let Ok(page) = self.text_extract_context().extract_text_page(page) else {
            return String::new();
        };

        let mut selected = Vec::new();
        let mut space = false;
        for glyph in page.glyphs {
            if glyph.ch.is_whitespace() {
                space = true;
                continue;
            }
            let Some(b) = glyph.bbox else { continue };
            let x = (b.x0 + b.x1) * 0.5;
            let y = (b.y0 + b.y1) * 0.5;
            if !(r.x0..=r.x1).contains(&x) || !(r.y0..=r.y1).contains(&y) || glyph.ch.is_control() {
                continue;
            }
            selected.push((b, glyph.ch, space));
            space = false;
        }
        // PDF content streams can draw fragments of a line in any order.
        if selected
            .iter()
            .any(|(b, _, _)| b.height() > r.height() * 0.5)
        {
            selected.sort_by(|a, b| a.0.x0.total_cmp(&b.0.x0));
        }
        let mut text = String::new();
        for (_, ch, space) in selected {
            if space && !text.is_empty() {
                text.push(' ');
            }
            text.push(ch);
        }
        text
    }
}
