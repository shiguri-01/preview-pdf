mod backend;
mod encoding;
mod outline;
mod text;

use std::path::PathBuf;

use hayro::RenderCache;
use hayro::hayro_syntax::Pdf;

pub struct HayroPdfBackend {
    path: PathBuf,
    doc_id: u64,
    pdf: Pdf,
}

struct HayroRenderContext<'a> {
    backend: &'a HayroPdfBackend,
    render_cache: RenderCache<'a>,
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crate::backend::test_support::{
        build_pdf, build_pdf_from_objects, build_pdf_with_raw_streams, unique_temp_path,
    };
    use crate::error::AppError;

    use crate::backend::PdfBackend;

    use super::HayroPdfBackend;

    #[test]
    fn open_rejects_directory_path() {
        let dir = unique_temp_path("dir");
        fs::create_dir_all(&dir).expect("test directory should be created");

        let result = HayroPdfBackend::open(&dir);
        assert!(matches!(
            result,
            Err(AppError::InvalidArgument(message))
                if message == "pdf path must be a regular file"
        ));

        fs::remove_dir_all(&dir).expect("test directory should be removed");
    }

    #[test]
    fn open_and_render_valid_pdf_exposes_metadata_and_rgba_frame() {
        let file = unique_temp_path("file.pdf");
        fs::write(&file, build_pdf(&["first page", "second page"]))
            .expect("test file should be created");

        let backend = HayroPdfBackend::open(&file).expect("regular file path should be accepted");
        assert_eq!(backend.path(), file.as_path());
        assert_eq!(backend.page_count(), 2);
        assert_ne!(backend.doc_id(), 0);

        let (width, height) = backend
            .page_dimensions(0)
            .expect("dimensions should be available");
        assert!((width - 300.0).abs() < f32::EPSILON);
        assert!((height - 300.0).abs() < f32::EPSILON);

        let frame = backend.render_page(0, 1.0).expect("render should succeed");
        assert!(frame.width > 0);
        assert!(frame.height > 0);
        assert_eq!(
            frame.pixels.len(),
            frame.width as usize * frame.height as usize * 4
        );

        fs::remove_file(&file).expect("test file should be removed");
    }

    #[test]
    fn doc_id_is_stable_for_identical_content_and_changes_on_update() {
        let file = unique_temp_path("doc_id.pdf");
        let first = build_pdf(&["alpha"]);
        let second = build_pdf(&["bravo"]);
        assert_eq!(
            first.len(),
            second.len(),
            "fixture PDFs must be the same byte length"
        );

        fs::write(&file, first).expect("first test pdf should be created");
        let opened_first = HayroPdfBackend::open(&file).expect("first backend should open");
        let reopened_first = HayroPdfBackend::open(&file).expect("second open should succeed");
        assert_eq!(opened_first.doc_id(), reopened_first.doc_id());

        fs::write(&file, second).expect("second test pdf should replace first");
        let opened_second = HayroPdfBackend::open(&file).expect("updated backend should open");
        assert_ne!(opened_first.doc_id(), opened_second.doc_id());

        fs::remove_file(&file).expect("test file should be removed");
    }

    #[test]
    fn render_page_rejects_out_of_range_page() {
        let file = unique_temp_path("render.pdf");
        fs::write(&file, build_pdf(&["hello"])).expect("test file should be created");
        let backend = HayroPdfBackend::open(&file).expect("backend should open");

        let err = backend
            .render_page(8, 1.0)
            .expect_err("page should be invalid");
        assert!(matches!(
            err,
            AppError::InvalidArgument(message) if message == "page index is out of range"
        ));

        fs::remove_file(&file).expect("test file should be removed");
    }

    #[test]
    fn extract_text_page_isolates_requested_page_text() {
        let file = unique_temp_path("text.pdf");
        fs::write(&file, build_pdf(&["hello world", "second page"]))
            .expect("test file should be created");

        let backend = HayroPdfBackend::open(&file).expect("backend should open");
        let text = backend
            .extract_text_page(0)
            .expect("extract should succeed")
            .plain_text();
        let normalized: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
        assert!(normalized.contains("helloworld"));
        assert!(
            !normalized.contains("secondpage"),
            "page 0 extraction leaked text from another page: {text:?}"
        );

        fs::remove_file(&file).expect("test file should be removed");
    }

    #[test]
    fn extract_text_page_preserves_words_across_small_tj_kerning_adjustments() {
        let file = unique_temp_path("tj_gap.pdf");
        fs::write(
            &file,
            build_pdf_with_raw_streams(&["BT /F1 14 Tf 36 260 Td [(hello) -220 (world)] TJ ET"]),
        )
        .expect("test file should be created");

        let backend = HayroPdfBackend::open(&file).expect("backend should open");
        let text = backend
            .extract_text_page(0)
            .expect("extract should succeed")
            .plain_text();
        let lower = text.to_lowercase();
        assert!(
            lower.contains("helloworld") && !lower.contains("hello world"),
            "expected stable extraction without false splits, got: {text:?}"
        );

        fs::remove_file(&file).expect("test file should be removed");
    }

    #[test]
    fn render_context_renders_multiple_pages_with_reused_cache() {
        let file = unique_temp_path("render_context.pdf");
        fs::write(&file, build_pdf(&["first", "second"])).expect("test file should be created");

        let backend = HayroPdfBackend::open(&file).expect("backend should open");
        let mut render_context = backend.render_context();
        let first = render_context
            .render_page(0, 1.0)
            .expect("first page should render");
        let second = render_context
            .render_page(1, 1.0)
            .expect("second page should render");

        assert_eq!(
            first.pixels.len(),
            first.width as usize * first.height as usize * 4
        );
        assert_eq!(
            second.pixels.len(),
            second.width as usize * second.height as usize * 4
        );

        fs::remove_file(&file).expect("test file should be removed");
    }

    #[test]
    fn extract_outline_resolves_named_destinations_from_name_tree() {
        let file = unique_temp_path("outline_named_dest.pdf");
        fs::write(&file, build_pdf_with_named_outline()).expect("test file should be created");

        let backend = HayroPdfBackend::open(&file).expect("backend should open");
        let outline = backend
            .extract_outline()
            .expect("outline extraction should succeed");

        assert_eq!(outline.len(), 1);
        assert_eq!(outline[0].title, "Chapter 1");
        assert_eq!(outline[0].page, 0);

        fs::remove_file(&file).expect("test file should be removed");
    }

    #[test]
    fn extract_outline_handles_cyclic_named_destination_tree() {
        let file = unique_temp_path("outline_named_dest_cycle.pdf");
        fs::write(&file, build_pdf_with_cyclic_named_outline())
            .expect("test file should be created");

        let backend = HayroPdfBackend::open(&file).expect("backend should open");
        let outline = backend
            .extract_outline()
            .expect("outline extraction should succeed");

        assert_eq!(outline.len(), 1);
        assert_eq!(outline[0].title, "Chapter 1");
        assert_eq!(outline[0].page, 0);

        fs::remove_file(&file).expect("test file should be removed");
    }

    #[test]
    fn extract_outline_handles_named_destination_alias_cycles() {
        let file = unique_temp_path("outline_named_dest_alias_cycle.pdf");
        fs::write(&file, build_pdf_with_cyclic_named_outline_aliases())
            .expect("test file should be created");

        let backend = HayroPdfBackend::open(&file).expect("backend should open");
        let outline = backend
            .extract_outline()
            .expect("outline extraction should succeed");

        assert!(outline.is_empty());

        fs::remove_file(&file).expect("test file should be removed");
    }

    fn build_pdf_with_named_outline() -> Vec<u8> {
        let objects = vec![
            "<< /Type /Catalog /Pages 2 0 R /Outlines 4 0 R /Names << /Dests 7 0 R >> >>"
                .to_string(),
            "<< /Type /Pages /Kids [5 0 R] /Count 1 >>".to_string(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
            "<< /First 6 0 R /Last 6 0 R /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Resources << /Font << /F1 3 0 R >> >> /Contents 8 0 R >>".to_string(),
            "<< /Title (Chapter 1) /Parent 4 0 R /Dest (chapter-1) >>".to_string(),
            "<< /Names [(chapter-1) [5 0 R /Fit]] >>".to_string(),
            "<< /Length 36 >>\nstream\nBT /F1 14 Tf 36 260 Td (hello) Tj ET\nendstream".to_string(),
        ];

        build_pdf_from_objects(&objects)
    }

    fn build_pdf_with_cyclic_named_outline() -> Vec<u8> {
        let objects = vec![
            "<< /Type /Catalog /Pages 2 0 R /Outlines 4 0 R /Names << /Dests 7 0 R >> >>"
                .to_string(),
            "<< /Type /Pages /Kids [5 0 R] /Count 1 >>".to_string(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
            "<< /First 6 0 R /Last 6 0 R /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Resources << /Font << /F1 3 0 R >> >> /Contents 9 0 R >>".to_string(),
            "<< /Title (Chapter 1) /Parent 4 0 R /Dest (chapter-1) >>".to_string(),
            "<< /Kids [8 0 R] >>".to_string(),
            "<< /Names [(chapter-1) [5 0 R /Fit]] /Kids [7 0 R] >>".to_string(),
            "<< /Length 36 >>\nstream\nBT /F1 14 Tf 36 260 Td (hello) Tj ET\nendstream".to_string(),
        ];

        build_pdf_from_objects(&objects)
    }

    fn build_pdf_with_cyclic_named_outline_aliases() -> Vec<u8> {
        let objects = vec![
            "<< /Type /Catalog /Pages 2 0 R /Outlines 4 0 R /Names << /Dests 7 0 R >> >>"
                .to_string(),
            "<< /Type /Pages /Kids [5 0 R] /Count 1 >>".to_string(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
            "<< /First 6 0 R /Last 6 0 R /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Resources << /Font << /F1 3 0 R >> >> /Contents 8 0 R >>".to_string(),
            "<< /Title (Loop) /Parent 4 0 R /Dest (A) >>".to_string(),
            "<< /Names [(A) (B) (B) (A)] >>".to_string(),
            "<< /Length 36 >>\nstream\nBT /F1 14 Tf 36 260 Td (hello) Tj ET\nendstream".to_string(),
        ];

        build_pdf_from_objects(&objects)
    }
}
