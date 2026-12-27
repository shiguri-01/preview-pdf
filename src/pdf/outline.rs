use super::destination::{NamedDestination, destination_index, resolve_link_page};
use crate::error::{AppError, AppResult};
use crate::pdf::OutlineNode;
use hayro::hayro_syntax::Pdf;
use hayro::hayro_syntax::object::{
    Dict, ObjectIdentifier,
    dict::keys::{FIRST, NEXT, OUTLINES, TITLE},
};
use std::collections::{HashMap, HashSet};

use super::encoding::decode_pdf_text_string;

pub(super) fn extract_outline_nodes(backend: &Pdf) -> AppResult<Vec<OutlineNode>> {
    let xref = backend.xref();
    let Some(root) = xref.get::<Dict<'_>>(xref.root_id()) else {
        return Err(AppError::unsupported("failed to resolve pdf catalog"));
    };
    let Some(outlines_ref) = root.get_ref(OUTLINES) else {
        return Ok(Vec::new());
    };
    let Some(outlines) = xref.get::<Dict<'_>>(outlines_ref.into()) else {
        return Ok(Vec::new());
    };
    let Some(first_ref) = outlines.get_ref(FIRST) else {
        return Ok(Vec::new());
    };

    let (page_index, named_destinations) = destination_index(backend, root);
    let mut visited = HashSet::new();

    Ok(read_outline_siblings(
        xref,
        first_ref.into(),
        &page_index,
        &named_destinations,
        &mut visited,
    ))
}

fn read_outline_siblings<'a>(
    xref: &'a hayro::hayro_syntax::xref::XRef,
    start: ObjectIdentifier,
    page_index: &HashMap<ObjectIdentifier, usize>,
    named_destinations: &HashMap<Vec<u8>, NamedDestination<'a>>,
    visited: &mut HashSet<ObjectIdentifier>,
) -> Vec<OutlineNode> {
    let mut nodes = Vec::new();
    let mut current = Some(start);

    while let Some(id) = current {
        if !visited.insert(id) {
            break;
        }

        let Some(item) = xref.get::<Dict<'_>>(id) else {
            break;
        };
        let next = item.get_ref(NEXT).map(Into::into);
        let mut children = item
            .get_ref(FIRST)
            .map(|first| {
                read_outline_siblings(xref, first.into(), page_index, named_destinations, visited)
            })
            .unwrap_or_default();

        if let Some(page) = resolve_link_page(&item, xref, page_index, named_destinations) {
            nodes.push(OutlineNode {
                title: outline_title(&item),
                page,
                children,
            });
        } else {
            nodes.append(&mut children);
        }

        current = next;
    }

    nodes
}

fn outline_title(item: &Dict<'_>) -> String {
    let Some(title) = item.get::<hayro::hayro_syntax::object::String<'_>>(TITLE) else {
        return "(untitled)".to_string();
    };

    let decoded = decode_pdf_text_string(title.as_bytes()).trim().to_string();
    if decoded.is_empty() {
        "(untitled)".to_string()
    } else {
        decoded
    }
}
