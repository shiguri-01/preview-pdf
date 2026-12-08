use std::io::{IsTerminal, Read};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_syntax::Pdf;
use hayro::hayro_syntax::page::Page;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::{
    Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit, peniko::ImageAlphaType,
};
use hayro::{RenderCache, RenderSettings, render_into};
use kurbo::Affine;

use crate::error::{AppError, AppResult};

use super::outline::extract_outline_nodes;
use super::text::TextExtractCaches;
use super::{OutlineNode, RgbaFrame, TextPage};

const STDIN_DISPLAY_NAME: &str = "<stdin>";

static NEXT_DOC_EPOCH: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputSource {
    File(PathBuf),
    Stdin,
}

impl InputSource {
    pub fn from_arg(path: PathBuf) -> Self {
        if path.as_os_str() == "-" {
            Self::Stdin
        } else {
            Self::File(path)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DocEpoch(pub u64);

impl DocEpoch {
    fn next() -> Self {
        Self(NEXT_DOC_EPOCH.fetch_add(1, Ordering::Relaxed))
    }
}

enum DocumentOrigin {
    File { path: PathBuf, file_name: String },
    Stdin,
}

impl DocumentOrigin {
    fn file(path: PathBuf) -> Self {
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .map(ToString::to_string)
            .unwrap_or_else(|| path.display().to_string());
        Self::File { path, file_name }
    }

    fn path(&self) -> Option<&Path> {
        match self {
            Self::File { path, .. } => Some(path.as_path()),
            Self::Stdin => None,
        }
    }

    fn file_name(&self) -> &str {
        match self {
            Self::File { file_name, .. } => file_name,
            Self::Stdin => STDIN_DISPLAY_NAME,
        }
    }
}

pub struct PdfDocument {
    origin: DocumentOrigin,
    epoch: DocEpoch,
    page_count: NonZeroUsize,
    pdf: Pdf,
}

impl PdfDocument {
    pub fn validate_path(path: &Path) -> AppResult<()> {
        if path.as_os_str().is_empty() {
            return Err(AppError::invalid_argument("pdf path must not be empty"));
        }
        let meta = match std::fs::metadata(path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(AppError::io_with_context(
                    err,
                    format!("pdf file not found: {}", path.display()),
                ));
            }
            Err(err) => return Err(err.into()),
        };
        if !meta.is_file() {
            return Err(AppError::invalid_argument(
                "pdf path must be a regular file",
            ));
        }
        Ok(())
    }

    pub fn validate_stdin_is_piped(stdin_is_terminal: bool) -> AppResult<()> {
        if stdin_is_terminal {
            return Err(AppError::invalid_argument(
                "cannot read PDF from a terminal; pipe a PDF into stdin",
            ));
        }
        Ok(())
    }

    pub fn open(path: impl AsRef<Path>) -> AppResult<Self> {
        let path = path.as_ref();
        Self::validate_path(path)?;

        let bytes = Arc::new(std::fs::read(path)?);
        Self::from_bytes(path.to_path_buf(), bytes)
    }

    pub fn open_stdin() -> AppResult<Self> {
        let stdin = std::io::stdin();
        Self::validate_stdin_is_piped(stdin.is_terminal())?;
        Self::from_stdin(stdin.lock())
    }

    pub(crate) fn from_bytes(path: PathBuf, bytes: Arc<Vec<u8>>) -> AppResult<Self> {
        Self::parse_bytes(DocumentOrigin::file(path), bytes)
    }

    pub fn from_stdin(mut reader: impl Read) -> AppResult<Self> {
        let mut bytes = Vec::new();
        reader
            .read_to_end(&mut bytes)
            .map_err(|source| AppError::io_with_context(source, "reading PDF from stdin"))?;
        if bytes.is_empty() {
            return Err(AppError::invalid_argument("stdin is empty"));
        }
        Self::parse_bytes(DocumentOrigin::Stdin, Arc::new(bytes))
    }

    #[cfg(test)]
    pub(crate) fn from_stdin_bytes(bytes: Arc<Vec<u8>>) -> AppResult<Self> {
        Self::parse_bytes(DocumentOrigin::Stdin, bytes)
    }

    fn parse_bytes(origin: DocumentOrigin, bytes: Arc<Vec<u8>>) -> AppResult<Self> {
        if !bytes.as_slice().starts_with(b"%PDF-") {
            return Err(AppError::invalid_argument(
                "input is not a valid PDF header",
            ));
        }

        let pdf = Pdf::new(bytes)
            .map_err(|_| AppError::invalid_argument("failed to parse PDF with hayro"))?;
        let page_count = NonZeroUsize::new(pdf.pages().len())
            .ok_or_else(|| AppError::invalid_argument("pdf has no pages"))?;

        Ok(Self {
            origin,
            epoch: DocEpoch::next(),
            page_count,
            pdf,
        })
    }

    pub fn path(&self) -> Option<&Path> {
        self.origin.path()
    }

    pub fn file_name(&self) -> &str {
        self.origin.file_name()
    }

    pub fn epoch(&self) -> DocEpoch {
        self.epoch
    }

    pub fn page_count(&self) -> usize {
        self.page_count.get()
    }

    fn page(&self, page: usize) -> AppResult<&Page<'_>> {
        self.pdf
            .pages()
            .get(page)
            .ok_or(AppError::invalid_argument("page index is out of range"))
    }

    pub fn page_dimensions(&self, page: usize) -> AppResult<(f32, f32)> {
        Ok(self.page(page)?.render_dimensions())
    }

    pub fn render_context(&self) -> PdfRenderContext<'_> {
        PdfRenderContext {
            document: self,
            render_cache: RenderCache::new(),
            vello_ctx: None,
            vello_resources: Resources::new(),
        }
    }

    pub fn text_extract_context(&self) -> PdfTextExtractContext<'_> {
        PdfTextExtractContext {
            document: self,
            caches: TextExtractCaches::new(),
        }
    }

    #[cfg(test)]
    pub fn extract_text_page(&self, page: usize) -> AppResult<TextPage> {
        self.text_extract_context().extract_text_page(page)
    }

    pub fn extract_outline(&self) -> AppResult<Vec<OutlineNode>> {
        extract_outline_nodes(&self.pdf)
    }
}

pub struct PdfRenderContext<'a> {
    document: &'a PdfDocument,
    render_cache: RenderCache<'a>,
    vello_ctx: Option<RenderContext>,
    vello_resources: Resources,
}

impl PdfRenderContext<'_> {
    pub fn render_page(&mut self, page: usize, scale: f32) -> AppResult<RgbaFrame> {
        if !scale.is_finite() || scale <= 0.0 {
            return Err(AppError::invalid_argument(
                "scale must be a positive finite value",
            ));
        }

        let page_ref = self.document.page(page)?;
        let dims = page_ref.render_dimensions();
        let effective_scale = super::clamp_scale_to_pixel_budget(scale, dims);
        let width = ((dims.0 * effective_scale) as u16).max(1);
        let height = ((dims.1 * effective_scale) as u16).max(1);
        let ctx = match &mut self.vello_ctx {
            Some(ctx) => {
                if (ctx.width(), ctx.height()) == (width, height) {
                    ctx.reset();
                } else {
                    ctx.reset_and_resize(width, height);
                }
                ctx
            }
            None => self.vello_ctx.insert(RenderContext::new(width, height)),
        };

        let transform =
            Affine::scale_non_uniform(f64::from(effective_scale), f64::from(effective_scale))
                * page_ref.initial_transform(true).to_kurbo();
        let render_settings = RenderSettings::default();
        let interpreter_settings = InterpreterSettings::default();
        render_into(
            page_ref,
            &self.render_cache,
            &interpreter_settings,
            &render_settings,
            ctx,
            transform,
        );
        ctx.flush();

        let mut pixmap = Pixmap::new(ctx.width(), ctx.height());
        ctx.render_with(
            &mut pixmap,
            &mut self.vello_resources,
            RasterizerSettings {
                target_init: TargetInit::Clear(WHITE),
                ..Default::default()
            },
        );

        Ok(RgbaFrame {
            width: pixmap.width() as u32,
            height: pixmap.height() as u32,
            pixels: pixel_buffer_from_pixmap(pixmap),
        })
    }
}

pub struct PdfTextExtractContext<'a> {
    document: &'a PdfDocument,
    caches: TextExtractCaches<'a>,
}

impl PdfTextExtractContext<'_> {
    pub fn extract_text_page(&mut self, page: usize) -> AppResult<TextPage> {
        let page_ref = self.document.page(page)?;
        Ok(self.caches.extract_page(page_ref))
    }
}

fn pixel_buffer_from_pixmap(pixmap: Pixmap) -> Vec<u8> {
    let width = pixmap.width() as usize;
    let height = pixmap.height() as usize;
    let bytes = pixmap.take_rgba8(ImageAlphaType::AlphaPremultiplied);
    debug_assert_eq!(bytes.len(), width * height * 4);
    bytes
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tempfile::tempdir;

    use crate::error::AppError;
    use crate::pdf::test_support::{
        build_pdf, build_pdf_from_objects, build_pdf_with_raw_streams, plain_text, write_temp_pdf,
    };

    use super::{InputSource, PdfDocument};

    #[test]
    fn open_rejects_directory_path() {
        let dir = tempdir().expect("test directory should be created");
        let result = PdfDocument::open(dir.path());
        assert!(matches!(
            result,
            Err(AppError::InvalidArgument(message))
                if message == "pdf path must be a regular file"
        ));
    }

    #[test]
    fn open_and_render_valid_pdf_exposes_metadata_and_rgba_frame() {
        let file = write_temp_pdf("file", &build_pdf(&["first page", "second page"]));
        let doc = PdfDocument::open(&file).expect("regular file path should be accepted");
        assert_eq!(doc.path(), Some(&*file));
        assert_eq!(doc.page_count(), 2);
        assert_ne!(doc.epoch().0, 0);

        let (width, height) = doc
            .page_dimensions(0)
            .expect("dimensions should be available");
        assert!((width - 300.0).abs() < f32::EPSILON);
        assert!((height - 300.0).abs() < f32::EPSILON);

        let frame = doc
            .render_context()
            .render_page(0, 1.0)
            .expect("render should succeed");
        assert!(frame.width > 0);
        assert!(frame.height > 0);
        assert_eq!(
            frame.pixels.len(),
            frame.width as usize * frame.height as usize * 4
        );
    }

    #[test]
    fn epoch_advances_on_every_open() {
        let file = write_temp_pdf("epoch", &build_pdf(&["alpha"]));
        let first = PdfDocument::open(&file).expect("first open");
        let second = PdfDocument::open(&file).expect("second open");
        assert!(second.epoch() > first.epoch());
    }

    #[test]
    fn render_page_rejects_out_of_range_page() {
        let file = write_temp_pdf("render", &build_pdf(&["hello"]));
        let doc = PdfDocument::open(&file).expect("doc should open");

        let err = doc
            .render_context()
            .render_page(8, 1.0)
            .expect_err("page should be invalid");
        assert!(matches!(
            err,
            AppError::InvalidArgument(message) if message == "page index is out of range"
        ));
    }

    #[test]
    fn extract_text_page_isolates_requested_page_text() {
        let file = write_temp_pdf("text", &build_pdf(&["hello world", "second page"]));

        let doc = PdfDocument::open(&file).expect("doc should open");
        let page = doc.extract_text_page(0).expect("extract should succeed");
        let text = plain_text(&page);
        let normalized: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
        assert!(normalized.contains("helloworld"));
        assert!(!normalized.contains("secondpage"));
    }

    #[test]
    fn extract_text_page_preserves_words_across_small_tj_kerning_adjustments() {
        let file = write_temp_pdf(
            "tj_gap",
            &build_pdf_with_raw_streams(&["BT /F1 14 Tf 36 260 Td [(hello) -220 (world)] TJ ET"]),
        );

        let doc = PdfDocument::open(&file).expect("doc should open");
        let page = doc.extract_text_page(0).expect("extract should succeed");
        let text = plain_text(&page).to_lowercase();
        assert!(text.contains("helloworld") && !text.contains("hello world"));
    }

    #[test]
    fn render_context_renders_multiple_pages_with_reused_cache() {
        let file = write_temp_pdf("render_context", &build_pdf(&["first", "second"]));

        let doc = PdfDocument::open(&file).expect("doc should open");
        let mut render_context = doc.render_context();
        let first = render_context.render_page(0, 1.0).expect("first page");
        let second = render_context.render_page(1, 1.0).expect("second page");

        assert_eq!(
            first.pixels.len(),
            first.width as usize * first.height as usize * 4
        );
        assert_eq!(
            second.pixels.len(),
            second.width as usize * second.height as usize * 4
        );
    }

    #[test]
    fn extract_outline_resolves_named_destinations_and_handles_cycles() {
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
        let file = write_temp_pdf("outline_named_dest", &build_pdf_from_objects(&objects));
        let doc = PdfDocument::open(&file).expect("doc should open");
        let outline = doc.extract_outline().expect("outline should extract");
        assert_eq!(outline.len(), 1);
        assert_eq!(outline[0].title, "Chapter 1");
        assert_eq!(outline[0].page, 0);
    }

    #[test]
    fn input_source_and_stdin_validation_enforce_origin_and_tty_rules() {
        assert_eq!(
            InputSource::from_arg(PathBuf::from("-")),
            InputSource::Stdin
        );
        assert_eq!(
            InputSource::from_arg(PathBuf::from("./-")),
            InputSource::File(PathBuf::from("./-"))
        );

        assert!(PdfDocument::validate_stdin_is_piped(false).is_ok());
        assert!(matches!(
            PdfDocument::validate_stdin_is_piped(true),
            Err(AppError::InvalidArgument(msg)) if msg.contains("pipe a PDF into stdin")
        ));
    }

    #[test]
    fn from_stdin_opens_valid_pdf_and_rejects_empty_or_invalid_input() {
        let valid_bytes = build_pdf(&["stdin page one", "stdin page two"]);
        let doc =
            PdfDocument::from_stdin(valid_bytes.as_slice()).expect("valid stdin pdf should open");
        assert_eq!(doc.path(), None);
        assert_eq!(doc.file_name(), "<stdin>");
        assert_eq!(doc.page_count(), 2);

        let frame = doc
            .render_context()
            .render_page(0, 1.0)
            .expect("stdin pdf page should render");
        assert!(frame.width > 0);
        assert!(frame.height > 0);

        assert!(matches!(
            PdfDocument::from_stdin(&b""[..]),
            Err(AppError::InvalidArgument(msg)) if msg == "stdin is empty"
        ));

        assert!(matches!(
            PdfDocument::from_stdin(&b"not a pdf"[..]),
            Err(AppError::InvalidArgument(msg)) if msg == "input is not a valid PDF header"
        ));
    }

    #[test]
    fn render_page_clamps_giant_page_scale_to_pixel_budget() {
        let doc = super::super::test_support::doc_from_page_sizes(&[(12_000.0, 12_000.0)]);
        let mut ctx = doc.render_context();
        let frame = ctx
            .render_page(0, 1.0)
            .expect("oversize page should clamp cleanly");
        assert!(
            u64::from(frame.width) * u64::from(frame.height)
                <= super::super::MAX_RENDER_PIXELS as u64,
            "got {}x{}",
            frame.width,
            frame.height
        );
    }
}
