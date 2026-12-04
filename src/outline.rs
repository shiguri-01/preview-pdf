use std::sync::Arc;

use crate::error::AppResult;
use crate::pdf::{DocEpoch, OutlineNode, PdfDocument};
use crate::viewport::PageIndex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineEntry {
    pub title: String,
    pub page: PageIndex,
    pub depth: usize,
}

#[derive(Default)]
pub struct OutlineCache {
    loaded: Option<LoadedOutline>,
}

struct LoadedOutline {
    epoch: DocEpoch,
    entries: Arc<[OutlineEntry]>,
}

impl OutlineCache {
    pub fn ensure_loaded(&mut self, doc: &PdfDocument) -> AppResult<Arc<[OutlineEntry]>> {
        if let Some(loaded) = &self.loaded
            && loaded.epoch == doc.epoch()
        {
            return Ok(Arc::clone(&loaded.entries));
        }

        let nodes = doc.extract_outline()?;
        let mut entries = Vec::new();
        flatten_outline(&nodes, 0, &mut entries);
        let entries: Arc<[OutlineEntry]> = Arc::from(entries);
        self.loaded = Some(LoadedOutline {
            epoch: doc.epoch(),
            entries: Arc::clone(&entries),
        });
        Ok(entries)
    }

    pub fn entries(&self) -> &[OutlineEntry] {
        self.loaded
            .as_ref()
            .map(|loaded| loaded.entries.as_ref())
            .unwrap_or(&[])
    }

    pub fn clear(&mut self) {
        self.loaded = None;
    }
}

fn flatten_outline(nodes: &[OutlineNode], depth: usize, entries: &mut Vec<OutlineEntry>) {
    let mut stack = nodes
        .iter()
        .rev()
        .map(|node| (node, depth))
        .collect::<Vec<_>>();

    while let Some((node, node_depth)) = stack.pop() {
        entries.push(OutlineEntry {
            title: node.title.clone(),
            page: PageIndex::new(node.page),
            depth: node_depth,
        });

        stack.extend(
            node.children
                .iter()
                .rev()
                .map(|child| (child, node_depth + 1)),
        );
    }
}

#[cfg(test)]
mod tests {
    use crate::pdf::test_support::doc_with_outline;
    use crate::viewport::PageIndex;

    use super::OutlineCache;

    #[test]
    fn outline_cache_loads_flattens_and_reloads_on_epoch_change() {
        let doc1 = doc_with_outline(&["A", "B", "C"], &[("Intro", 0), ("Body", 1)]);
        let doc2 = doc_with_outline(&["X", "Y"], &[("Alpha", 0), ("Beta", 1)]);
        let mut cache = OutlineCache::default();

        let first = cache.ensure_loaded(&doc1).expect("outline 1 should load");
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].title, "Intro");
        assert_eq!(first[1].page, PageIndex(1));

        let second = cache.ensure_loaded(&doc2).expect("outline 2 should load");
        assert_eq!(second.len(), 2);
        assert_eq!(second[0].title, "Alpha");
        assert_eq!(second[1].title, "Beta");
    }
}
