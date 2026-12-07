use std::cell::RefCell;
use std::sync::Arc;

use crossterm::terminal;
use fast_image_resize as fr;
use image::{DynamicImage, RgbaImage};
use ratatui::Frame;
use ratatui::buffer::CellDiffOption;
use ratatui::layout::{Rect, Size};
use ratatui::widgets::Clear;
use ratatui_image::picker::{Capability, Picker, ProtocolType};
use ratatui_image::protocol::Protocol;
use ratatui_image::protocol::halfblocks::{HalfBlock, Halfblocks};
use ratatui_image::{FilterType, Image, Resize};

use crate::config::GraphicsProtocol;
use crate::error::{AppError, AppResult};

const SIMD_FILTER: fr::FilterType = fr::FilterType::CatmullRom;
const ENCODE_RESIZE_FILTER: FilterType = FilterType::Nearest;

thread_local! {
    static SIMD_RESIZER: RefCell<fr::Resizer> = RefCell::new(fr::Resizer::new());
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HorizontalAlign {
    Start,
    Center,
    End,
}

#[derive(Debug, Clone)]
pub struct GraphicsContext {
    picker: Arc<Picker>,
    preview_picker: Arc<Picker>,
    protocol_type: ProtocolType,
    cell_px: (u16, u16),
}

impl GraphicsContext {
    fn from_picker(picker: Picker) -> Self {
        let protocol_type = picker.protocol_type();
        let cell_px = (picker.font_size().width, picker.font_size().height);
        let preview_picker = if protocol_type == ProtocolType::Halfblocks {
            None
        } else {
            let mut p = picker.clone();
            p.set_protocol_type(ProtocolType::Halfblocks);
            Some(Arc::new(p))
        };
        let picker = Arc::new(picker);
        let preview_picker = preview_picker.unwrap_or_else(|| Arc::clone(&picker));
        Self {
            picker,
            preview_picker,
            protocol_type,
            cell_px,
        }
    }

    pub fn probe_interactive(requested: Option<GraphicsProtocol>) -> Self {
        Self::from_picker(resolve_picker(requested))
    }

    #[cfg(any(test, feature = "dev-tools"))]
    pub fn headless_halfblocks() -> Self {
        Self::from_picker(Picker::halfblocks())
    }

    #[cfg(any(test, feature = "dev-tools"))]
    pub fn headless_for_protocol(protocol_type: ProtocolType) -> Self {
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(protocol_type);
        Self::from_picker(picker)
    }

    pub fn picker_for_quality(&self, preview: bool) -> Arc<Picker> {
        if preview {
            Arc::clone(&self.preview_picker)
        } else {
            Arc::clone(&self.picker)
        }
    }

    pub fn protocol_type(&self) -> ProtocolType {
        self.protocol_type
    }

    pub fn cell_px(&self) -> (u16, u16) {
        self.cell_px
    }

    pub fn max_base_render_scale(&self) -> f32 {
        match self.protocol_type {
            ProtocolType::Halfblocks => 1.0,
            ProtocolType::Sixel => 1.5,
            ProtocolType::Kitty | ProtocolType::Iterm2 => 2.5,
        }
    }
}

pub enum PixelSource<'a> {
    Borrowed {
        width: u32,
        height: u32,
        pixels: &'a [u8],
    },
    Owned {
        width: u32,
        height: u32,
        pixels: Vec<u8>,
    },
}

impl PixelSource<'_> {
    fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::Borrowed { width, height, .. } | Self::Owned { width, height, .. } => {
                (*width, *height)
            }
        }
    }

    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Borrowed { pixels, .. } => pixels,
            Self::Owned { pixels, .. } => pixels,
        }
    }

    fn into_vec(self) -> Vec<u8> {
        match self {
            Self::Borrowed { pixels, .. } => pixels.to_vec(),
            Self::Owned { pixels, .. } => pixels,
        }
    }
}

pub struct EncodedSlot {
    pub protocol: Protocol,
    pub fit_area: Rect,
    pub cost_bytes: usize,
}

pub fn encode_slot_protocol(
    picker: &Picker,
    frame: PixelSource<'_>,
    target_rect: Rect,
    cell_px: (u16, u16),
    align: HorizontalAlign,
    allow_upscale: bool,
) -> AppResult<EncodedSlot> {
    let (src_w, src_h) = frame.dimensions();
    let fit_area = aligned_fit_area(src_w, src_h, cell_px, target_rect, align, allow_upscale);

    if picker.protocol_type() == ProtocolType::Halfblocks {
        let dst_w = u32::from(fit_area.width.max(1));
        let dst_h = u32::from(fit_area.height.max(1)).saturating_mul(2);
        let (out_w, out_h, pixels) = resize_rgba_to(src_w, src_h, frame, dst_w, dst_h)?;
        let image = RgbaImage::from_raw(out_w, out_h, pixels).ok_or(AppError::invalid_argument(
            "rgba frame pixels length does not match dimensions",
        ))?;
        let hb = Halfblocks::new(
            DynamicImage::ImageRgba8(image),
            Size::new(fit_area.width.max(1), fit_area.height.max(1)),
        )
        .map_err(|_| AppError::unsupported("failed to encode image for halfblocks protocol"))?;
        let cost_bytes = usize::from(fit_area.width)
            .saturating_mul(usize::from(fit_area.height))
            .saturating_mul(std::mem::size_of::<HalfBlock>())
            .max(1024);
        return Ok(EncodedSlot {
            protocol: Protocol::Halfblocks(hb),
            fit_area,
            cost_bytes,
        });
    }

    let max_w = u32::from(fit_area.width.max(1)).saturating_mul(u32::from(cell_px.0.max(1)));
    let max_h = u32::from(fit_area.height.max(1)).saturating_mul(u32::from(cell_px.1.max(1)));
    let (out_w, out_h, pixels) = if let Some((dst_w, dst_h)) =
        fit_resize_dimensions(src_w, src_h, max_w, max_h, allow_upscale)
    {
        resize_rgba_to(src_w, src_h, frame, dst_w, dst_h)?
    } else {
        (src_w, src_h, frame.into_vec())
    };
    let image_bytes = pixels.len();
    let image = RgbaImage::from_raw(out_w, out_h, pixels).ok_or(AppError::invalid_argument(
        "rgba frame pixels length does not match dimensions",
    ))?;
    let protocol = picker
        .new_protocol(
            DynamicImage::ImageRgba8(image),
            fit_area.into(),
            Resize::Fit(Some(ENCODE_RESIZE_FILTER)),
        )
        .map_err(|_| {
            AppError::unsupported("failed to encode image for terminal graphics protocol")
        })?;
    let proto_size = protocol.size();
    let final_fit_area =
        if proto_size.width == fit_area.width && proto_size.height == fit_area.height {
            fit_area
        } else {
            align_rect_within(fit_area, proto_size.width, proto_size.height, align)
        };
    let cost_bytes = match &protocol {
        Protocol::Halfblocks(_) => usize::from(proto_size.width)
            .saturating_mul(usize::from(proto_size.height))
            .saturating_mul(std::mem::size_of::<HalfBlock>()),
        Protocol::Sixel(s) => s.data.len(),
        Protocol::ITerm2(i) => i.data.len(),
        Protocol::Kitty(_) => image_bytes.saturating_mul(4) / 3,
    }
    .max(1024);
    Ok(EncodedSlot {
        protocol,
        fit_area: final_fit_area,
        cost_bytes,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImageOcclusion {
    #[default]
    None,
    StatusOverlay,
    ModalOrReset,
}

pub struct GraphicsBlitter<K> {
    last_drawn_keys: [Option<K>; 2],
    last_drawn_areas: [Option<Rect>; 2],
    pub occlusion: ImageOcclusion,
}

impl<K> Default for GraphicsBlitter<K> {
    fn default() -> Self {
        Self {
            last_drawn_keys: [None, None],
            last_drawn_areas: [None, None],
            occlusion: ImageOcclusion::None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DrawSlotParams<K> {
    pub slot_index: usize,
    pub key: K,
    pub force_redraw: bool,
}

impl<K: Copy + Eq> GraphicsBlitter<K> {
    pub fn clear_drawn_tracking(&mut self) {
        self.last_drawn_keys = [None, None];
        self.last_drawn_areas = [None, None];
    }

    pub fn reset_for_redraw(&mut self) {
        self.clear_drawn_tracking();
        self.occlusion = ImageOcclusion::ModalOrReset;
    }

    pub fn preserve_drawn_slots(&self, frame: &mut Frame<'_>, bounds: Rect) {
        for area in self.last_drawn_areas.iter().flatten() {
            let clipped = area.intersection(bounds);
            if clipped.width > 0 && clipped.height > 0 {
                preserve_terminal_area(frame, clipped);
            }
        }
    }

    pub fn clear_vacated_slots(
        &mut self,
        frame: &mut Frame<'_>,
        active_slots: usize,
        bounds: Rect,
    ) {
        for idx in active_slots..2 {
            if let Some(old_area) = self.last_drawn_areas[idx].take() {
                clear_clipped(frame, old_area, bounds);
            }
            self.last_drawn_keys[idx] = None;
        }
    }

    pub fn prepare_slot_clears(
        &mut self,
        frame: &mut Frame<'_>,
        bounds: Rect,
        force_redraw: bool,
        planned: [Option<(K, Rect, Rect)>; 2],
    ) {
        for (idx, slot) in planned.into_iter().enumerate() {
            let Some((key, render_area, target_area)) = slot else {
                continue;
            };
            let preserved = !force_redraw
                && self.last_drawn_keys[idx] == Some(key)
                && self.last_drawn_areas[idx] == Some(render_area);
            if preserved {
                continue;
            }
            if force_redraw || self.last_drawn_areas[idx] != Some(render_area) {
                if let Some(old_area) = self.last_drawn_areas[idx] {
                    clear_clipped(frame, old_area, bounds);
                }
                clear_clipped(frame, target_area, bounds);
            }
        }
    }

    pub fn draw_slot(
        &mut self,
        frame: &mut Frame<'_>,
        encoded: &EncodedSlot,
        params: DrawSlotParams<K>,
    ) -> AppResult<()> {
        let DrawSlotParams {
            slot_index,
            key,
            force_redraw,
        } = params;
        let render_area = encoded.fit_area;
        if !force_redraw
            && self.last_drawn_keys.get(slot_index).copied().flatten() == Some(key)
            && self.last_drawn_areas.get(slot_index).copied().flatten() == Some(render_area)
        {
            preserve_terminal_area(frame, render_area);
            return Ok(());
        }

        frame.render_widget(Image::new(&encoded.protocol), render_area);

        if slot_index < 2 {
            self.last_drawn_keys[slot_index] = Some(key);
            self.last_drawn_areas[slot_index] = Some(render_area);
        }
        Ok(())
    }
}

fn clear_clipped(frame: &mut Frame<'_>, area: Rect, bounds: Rect) {
    let clipped = area.intersection(bounds);
    if clipped.width > 0 && clipped.height > 0 {
        frame.render_widget(Clear, clipped);
    }
}

fn preserve_terminal_area(frame: &mut Frame<'_>, area: Rect) {
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = frame.buffer_mut().cell_mut((x, y)) {
                cell.set_diff_option(CellDiffOption::Skip);
            }
        }
    }
}

pub fn aligned_fit_area(
    image_width_px: u32,
    image_height_px: u32,
    cell_px: (u16, u16),
    area: Rect,
    horizontal_align: HorizontalAlign,
    allow_upscale: bool,
) -> Rect {
    if area.width == 0 || area.height == 0 {
        return area;
    }

    let cell_w = u32::from(cell_px.0.max(1));
    let cell_h = u32::from(cell_px.1.max(1));
    let max_w = u32::from(area.width).saturating_mul(cell_w);
    let max_h = u32::from(area.height).saturating_mul(cell_h);

    let (fit_w, fit_h) =
        fit_resize_dimensions(image_width_px, image_height_px, max_w, max_h, allow_upscale)
            .unwrap_or((image_width_px, image_height_px));

    let width_cells = px_to_cells_ceil(fit_w, cell_w, area.width);
    let height_cells = px_to_cells_ceil(fit_h, cell_h, area.height);
    align_rect_within(area, width_cells, height_cells, horizontal_align)
}

fn px_to_cells_ceil(px: u32, cell_px: u32, max_cells: u16) -> u16 {
    let cells = px.saturating_add(cell_px.saturating_sub(1)) / cell_px.max(1);
    cells.max(1).min(u32::from(max_cells)) as u16
}

fn align_rect_within(
    area: Rect,
    width: u16,
    height: u16,
    horizontal_align: HorizontalAlign,
) -> Rect {
    let width = width.max(1).min(area.width);
    let height = height.max(1).min(area.height);
    let spare_w = area.width.saturating_sub(width);
    let x = match horizontal_align {
        HorizontalAlign::Start => area.x,
        HorizontalAlign::Center => area.x + spare_w / 2,
        HorizontalAlign::End => area.x + spare_w,
    };
    let y = area.y + area.height.saturating_sub(height) / 2;
    Rect::new(x, y, width, height)
}

pub fn fit_resize_dimensions(
    src_width: u32,
    src_height: u32,
    max_width: u32,
    max_height: u32,
    allow_upscale: bool,
) -> Option<(u32, u32)> {
    if src_width == 0 || src_height == 0 || max_width == 0 || max_height == 0 {
        return None;
    }
    if !allow_upscale && src_width <= max_width && src_height <= max_height {
        return None;
    }

    let width_limited = (max_width as u64).saturating_mul(src_height as u64)
        <= (max_height as u64).saturating_mul(src_width as u64);

    let (dst_w, dst_h) = if width_limited {
        let w = max_width.max(1);
        let h = ((src_height as u64).saturating_mul(w as u64) / src_width as u64).max(1) as u32;
        (w, h.min(max_height.max(1)))
    } else {
        let h = max_height.max(1);
        let w = ((src_width as u64).saturating_mul(h as u64) / src_height as u64).max(1) as u32;
        (w.min(max_width.max(1)), h)
    };

    if dst_w == src_width && dst_h == src_height {
        None
    } else {
        Some((dst_w, dst_h))
    }
}

fn resize_rgba_to(
    src_w: u32,
    src_h: u32,
    frame: PixelSource<'_>,
    dst_w: u32,
    dst_h: u32,
) -> AppResult<(u32, u32, Vec<u8>)> {
    if src_w == dst_w && src_h == dst_h {
        return Ok((dst_w, dst_h, frame.into_vec()));
    }

    let src = fr::images::ImageRef::new(src_w, src_h, frame.as_slice(), fr::PixelType::U8x4)
        .map_err(|_| {
            AppError::invalid_argument("rgba frame pixels length does not match dimensions")
        })?;
    let mut dst = fr::images::Image::new(dst_w, dst_h, fr::PixelType::U8x4);
    let options = fr::ResizeOptions::new().resize_alg(fr::ResizeAlg::Convolution(SIMD_FILTER));
    SIMD_RESIZER.with_borrow_mut(|resizer| {
        resizer
            .resize(&src, &mut dst, &options)
            .map_err(|_| AppError::unsupported("failed to resize frame with SIMD"))
    })?;
    Ok((dst_w, dst_h, dst.into_vec()))
}

fn resolve_picker(requested: Option<GraphicsProtocol>) -> Picker {
    let mut picker = match requested {
        None | Some(GraphicsProtocol::Auto) => {
            Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks())
        }
        Some(GraphicsProtocol::Halfblocks) => Picker::halfblocks(),
        Some(protocol) => {
            let mut p = Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks());
            p.set_protocol_type(match protocol {
                GraphicsProtocol::Sixel => ProtocolType::Sixel,
                GraphicsProtocol::Kitty => ProtocolType::Kitty,
                GraphicsProtocol::Iterm2 => ProtocolType::Iterm2,
                GraphicsProtocol::Auto | GraphicsProtocol::Halfblocks => ProtocolType::Halfblocks,
            });
            p
        }
    };

    let protocol_type = picker.protocol_type();
    let current_font = (picker.font_size().width, picker.font_size().height);
    let resolved = cell_size_from_window_size().or_else(|| cell_size_from_caps(&picker));
    if let Some(cell_px) = resolved
        && cell_px != current_font
    {
        #[allow(deprecated)]
        let mut rebuilt = Picker::from_fontsize(cell_px.into());
        rebuilt.set_protocol_type(protocol_type);
        picker = rebuilt;
    }
    picker
}

fn cell_size_from_window_size() -> Option<(u16, u16)> {
    let win = terminal::window_size().ok()?;
    if win.width == 0 || win.height == 0 || win.columns == 0 || win.rows == 0 {
        return None;
    }
    let cw = win.width / win.columns;
    let ch = win.height / win.rows;
    (cw > 0 && ch > 0).then_some((cw, ch))
}

fn cell_size_from_caps(picker: &Picker) -> Option<(u16, u16)> {
    picker.capabilities().iter().find_map(|cap| match cap {
        Capability::CellSize(Some((w, h))) if *w > 0 && *h > 0 => Some((*w, *h)),
        _ => None,
    })
}
