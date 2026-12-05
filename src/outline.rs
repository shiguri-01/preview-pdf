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
    entries: Vec<OutlineEntry>,
}

impl OutlineCache {
    pub fn ensure_loaded(&mut self, doc: &PdfDocument) -> AppResult<&[OutlineEntry]> {
        let needs_load = self
            .loaded
            .as_ref()
            .is_none_or(|loaded| loaded.epoch != doc.epoch());
        if needs_load {
            let nodes = doc.extract_outline()?;
            let mut entries = Vec::new();
            flatten_outline(&nodes, 0, &mut entries);
            self.loaded = Some(LoadedOutline {
                epoch: doc.epoch(),
                entries,
            });
        }
        Ok(self.entries())
    }

    pub fn entries(&self) -> &[OutlineEntry] {
        self.loaded
            .as_ref()
            .map(|loaded| loaded.entries.as_slice())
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
