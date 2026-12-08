use std::borrow::Cow;
use std::cell::RefCell;
use std::env;
use std::io::{self, IsTerminal};
use std::sync::Arc;
use std::time::Duration;

use crossterm::terminal;
use fast_image_resize as fr;
use image::{DynamicImage, RgbaImage};
use ratatui::Frame;
use ratatui::buffer::CellDiffOption;
use ratatui::layout::{Rect, Size};
use ratatui::widgets::Clear;
use ratatui_image::picker::cap_parser::QueryStdioOptions;
use ratatui_image::picker::{Capability, Picker, ProtocolType};
use ratatui_image::protocol::Protocol;
use ratatui_image::protocol::halfblocks::{HalfBlock, Halfblocks};
use ratatui_image::{FilterType, Image, Resize};

use crate::config::GraphicsProtocol;
use crate::error::{AppError, AppResult};

const SIMD_FILTER: fr::FilterType = fr::FilterType::CatmullRom;
const ENCODE_RESIZE_FILTER: FilterType = FilterType::Nearest;
const STDIO_PROBE_TIMEOUT: Duration = Duration::from_millis(200);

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
}

impl GraphicsContext {
    fn from_picker(picker: Picker) -> Self {
        Self {
            picker: Arc::new(picker),
        }
    }

    pub fn probe_interactive(requested: Option<GraphicsProtocol>) -> Self {
        Self::from_picker(resolve_picker(requested))
    }

    #[cfg(any(test, feature = "dev-tools"))]
    pub fn headless_halfblocks() -> Self {
        Self::headless_for_protocol(ProtocolType::Halfblocks)
    }

    #[cfg(any(test, feature = "dev-tools"))]
    pub fn headless_for_protocol(protocol_type: ProtocolType) -> Self {
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(protocol_type);
        Self::from_picker(picker)
    }

    pub fn picker(&self) -> Arc<Picker> {
        Arc::clone(&self.picker)
    }

    pub fn cell_px(&self) -> (u16, u16) {
        let font = self.picker.font_size();
        (font.width, font.height)
    }

    pub fn max_base_render_scale(&self) -> f32 {
        match self.picker.protocol_type() {
            ProtocolType::Halfblocks => 1.0,
            ProtocolType::Sixel => 1.5,
            ProtocolType::Kitty | ProtocolType::Iterm2 => 2.5,
        }
    }
}

pub struct RgbaPixels<'a> {
    pub width: u32,
    pub height: u32,
    pub pixels: Cow<'a, [u8]>,
}

impl<'a> RgbaPixels<'a> {
    pub fn borrowed(width: u32, height: u32, pixels: &'a [u8]) -> Self {
        Self {
            width,
            height,
            pixels: Cow::Borrowed(pixels),
        }
    }

    pub fn owned(width: u32, height: u32, pixels: Vec<u8>) -> Self {
        Self {
            width,
            height,
            pixels: Cow::Owned(pixels),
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
    frame: RgbaPixels<'_>,
    target_rect: Rect,
    align: HorizontalAlign,
) -> AppResult<EncodedSlot> {
    let font = picker.font_size();
    let cell_px = (font.width, font.height);
    let fit_area = aligned_fit_area(frame.width, frame.height, cell_px, target_rect, align);

    if picker.protocol_type() == ProtocolType::Halfblocks {
        return encode_halfblocks(frame, fit_area);
    }
    encode_raster_protocol(picker, frame, fit_area, cell_px, align)
}

fn rgba_image_from_vec(width: u32, height: u32, pixels: Vec<u8>) -> AppResult<RgbaImage> {
    RgbaImage::from_raw(width, height, pixels).ok_or(AppError::invalid_argument(
        "rgba frame pixels length does not match dimensions",
    ))
}

fn encode_halfblocks(frame: RgbaPixels<'_>, fit_area: Rect) -> AppResult<EncodedSlot> {
    let dst_w = u32::from(fit_area.width.max(1));
    let dst_h = u32::from(fit_area.height.max(1)).saturating_mul(2);
    let (out_w, out_h, pixels) = resize_rgba_to(frame, dst_w, dst_h)?;
    let image_bytes = pixels.len();
    let image = rgba_image_from_vec(out_w, out_h, pixels)?;
    let hb = Halfblocks::new(
        DynamicImage::ImageRgba8(image),
        Size::new(fit_area.width.max(1), fit_area.height.max(1)),
    )
    .map_err(|_| AppError::unsupported("failed to encode image for halfblocks protocol"))?;
    let protocol = Protocol::Halfblocks(hb);
    let cost_bytes = estimate_protocol_cost(&protocol, image_bytes);
    Ok(EncodedSlot {
        protocol,
        fit_area,
        cost_bytes,
    })
}

fn encode_raster_protocol(
    picker: &Picker,
    frame: RgbaPixels<'_>,
    fit_area: Rect,
    cell_px: (u16, u16),
    align: HorizontalAlign,
) -> AppResult<EncodedSlot> {
    let (src_w, src_h) = (frame.width, frame.height);
    let max_w = u32::from(fit_area.width.max(1)).saturating_mul(u32::from(cell_px.0.max(1)));
    let max_h = u32::from(fit_area.height.max(1)).saturating_mul(u32::from(cell_px.1.max(1)));
    let (out_w, out_h, pixels) =
        if let Some((dst_w, dst_h)) = fit_resize_dimensions(src_w, src_h, max_w, max_h) {
            resize_rgba_to(frame, dst_w, dst_h)?
        } else {
            (src_w, src_h, frame.pixels.into_owned())
        };
    let image_bytes = pixels.len();
    let image = rgba_image_from_vec(out_w, out_h, pixels)?;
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
    let cost_bytes = estimate_protocol_cost(&protocol, image_bytes);
    Ok(EncodedSlot {
        protocol,
        fit_area: final_fit_area,
        cost_bytes,
    })
}

fn estimate_protocol_cost(protocol: &Protocol, image_bytes: usize) -> usize {
    match protocol {
        Protocol::Halfblocks(_) => {
            let size = protocol.size();
            usize::from(size.width)
                .saturating_mul(usize::from(size.height))
                .saturating_mul(std::mem::size_of::<HalfBlock>())
        }
        Protocol::Sixel(s) => s.data.len(),
        Protocol::ITerm2(i) => i.data.len(),
        Protocol::Kitty(_) => image_bytes.saturating_mul(4) / 3,
    }
    .max(1024)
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
    ) {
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
            return;
        }

        frame.render_widget(Image::new(&encoded.protocol), render_area);

        if slot_index < 2 {
            self.last_drawn_keys[slot_index] = Some(key);
            self.last_drawn_areas[slot_index] = Some(render_area);
        }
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

fn aligned_fit_area(
    image_width_px: u32,
    image_height_px: u32,
    cell_px: (u16, u16),
    area: Rect,
    horizontal_align: HorizontalAlign,
) -> Rect {
    if area.width == 0 || area.height == 0 {
        return area;
    }

    let cell_w = u32::from(cell_px.0.max(1));
    let cell_h = u32::from(cell_px.1.max(1));
    let max_w = u32::from(area.width).saturating_mul(cell_w);
    let max_h = u32::from(area.height).saturating_mul(cell_h);

    let (fit_w, fit_h) = fit_resize_dimensions(image_width_px, image_height_px, max_w, max_h)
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

fn fit_resize_dimensions(
    src_width: u32,
    src_height: u32,
    max_width: u32,
    max_height: u32,
) -> Option<(u32, u32)> {
    if src_width == 0 || src_height == 0 || max_width == 0 || max_height == 0 {
        return None;
    }
    if src_width <= max_width && src_height <= max_height {
        return None;
    }

    let width_limited = (max_width as u64).saturating_mul(src_height as u64)
        <= (max_height as u64).saturating_mul(src_width as u64);

    let (dst_w, dst_h) = if width_limited {
        let w = max_width;
        let h = ((src_height as u64).saturating_mul(w as u64) / src_width as u64).max(1) as u32;
        (w, h.min(max_height))
    } else {
        let h = max_height;
        let w = ((src_width as u64).saturating_mul(h as u64) / src_height as u64).max(1) as u32;
        (w.min(max_width), h)
    };

    if dst_w == src_width && dst_h == src_height {
        None
    } else {
        Some((dst_w, dst_h))
    }
}

fn resize_rgba_to(frame: RgbaPixels<'_>, dst_w: u32, dst_h: u32) -> AppResult<(u32, u32, Vec<u8>)> {
    if frame.width == dst_w && frame.height == dst_h {
        return Ok((dst_w, dst_h, frame.pixels.into_owned()));
    }

    let src = fr::images::ImageRef::new(
        frame.width,
        frame.height,
        frame.pixels.as_ref(),
        fr::PixelType::U8x4,
    )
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

fn query_stdio_picker(blacklist_protocols: Vec<ProtocolType>) -> Picker {
    let options = QueryStdioOptions {
        timeout: STDIO_PROBE_TIMEOUT,
        blacklist_protocols,
        ..QueryStdioOptions::default()
    };
    Picker::from_query_stdio_with_options(options).unwrap_or_else(|_| Picker::halfblocks())
}

fn non_tty_stdin_picker(window_cell_px: Option<(u16, u16)>) -> Picker {
    // Never probe stdio or spawn a blocking TTY reader when stdin is redirected:
    // ratatui-image's stdio probe reads from stdin, and a detached TTY reader
    // would race with crossterm's EventStream on timeout.
    if !io::stdout().is_terminal() {
        return Picker::halfblocks();
    }
    let Some(cell_px) = window_cell_px else {
        return Picker::halfblocks();
    };
    #[allow(deprecated)]
    let mut picker = Picker::from_fontsize(cell_px.into());
    if picker.protocol_type() == ProtocolType::Halfblocks
        && let Some(protocol) = kitty_protocol_from_env()
    {
        picker.set_protocol_type(protocol);
    }
    picker
}

fn kitty_protocol_from_env() -> Option<ProtocolType> {
    kitty_protocol_from_env_vars(
        env::var("TERM").ok().as_deref(),
        env::var("TERM_PROGRAM").ok().as_deref(),
    )
}

fn kitty_protocol_from_env_vars(
    term: Option<&str>,
    term_program: Option<&str>,
) -> Option<ProtocolType> {
    if term.is_some_and(|t| t.starts_with("tmux")) || term_program == Some("tmux") {
        return None;
    }
    if matches!(term, Some("xterm-kitty" | "xterm-ghostty"))
        || matches!(term_program, Some("kitty" | "ghostty"))
    {
        return Some(ProtocolType::Kitty);
    }
    None
}

fn explicit_protocol_type(protocol: GraphicsProtocol) -> Option<ProtocolType> {
    match protocol {
        GraphicsProtocol::Auto => None,
        GraphicsProtocol::Halfblocks => Some(ProtocolType::Halfblocks),
        GraphicsProtocol::Sixel => Some(ProtocolType::Sixel),
        GraphicsProtocol::Kitty => Some(ProtocolType::Kitty),
        GraphicsProtocol::Iterm2 => Some(ProtocolType::Iterm2),
    }
}

fn picker_with_cell_size(cell_px: (u16, u16), protocol_type: ProtocolType) -> Picker {
    #[allow(deprecated)]
    let mut picker = Picker::from_fontsize(cell_px.into());
    picker.set_protocol_type(protocol_type);
    picker
}

fn resolve_picker(requested: Option<GraphicsProtocol>) -> Picker {
    let window_cell_px = cell_size_from_window_size();
    let stdin_is_tty = io::stdin().is_terminal();
    let mut picker = match requested.and_then(explicit_protocol_type) {
        None => {
            if stdin_is_tty {
                query_stdio_picker(Vec::new())
            } else {
                non_tty_stdin_picker(window_cell_px)
            }
        }
        Some(ProtocolType::Halfblocks) => Picker::halfblocks(),
        Some(protocol_type) => {
            if let Some(cell_px) = window_cell_px {
                return picker_with_cell_size(cell_px, protocol_type);
            }
            let mut queried = if stdin_is_tty {
                query_stdio_picker(vec![ProtocolType::Kitty, ProtocolType::Sixel])
            } else {
                Picker::halfblocks()
            };
            queried.set_protocol_type(protocol_type);
            queried
        }
    };

    let protocol_type = picker.protocol_type();
    let current_font = (picker.font_size().width, picker.font_size().height);
    let resolved = window_cell_px.or_else(|| cell_size_from_caps(&picker));
    if let Some(cell_px) = resolved
        && cell_px != current_font
    {
        picker = picker_with_cell_size(cell_px, protocol_type);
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

#[cfg(test)]
mod tests {
    use ratatui_image::picker::ProtocolType;

    use super::{kitty_protocol_from_env_vars, non_tty_stdin_picker};

    #[test]
    fn non_tty_stdin_picker_falls_back_to_halfblocks_without_cell_size() {
        let picker = non_tty_stdin_picker(None);
        assert_eq!(picker.protocol_type(), ProtocolType::Halfblocks);
    }

    #[test]
    fn kitty_protocol_from_env_vars_detects_kitty_and_ghostty_outside_tmux() {
        assert_eq!(
            kitty_protocol_from_env_vars(Some("xterm-kitty"), None),
            Some(ProtocolType::Kitty)
        );
        assert_eq!(
            kitty_protocol_from_env_vars(Some("xterm-ghostty"), None),
            Some(ProtocolType::Kitty)
        );
        assert_eq!(
            kitty_protocol_from_env_vars(Some("xterm-256color"), Some("kitty")),
            Some(ProtocolType::Kitty)
        );
        assert_eq!(
            kitty_protocol_from_env_vars(Some("xterm-256color"), Some("ghostty")),
            Some(ProtocolType::Kitty)
        );
        assert_eq!(
            kitty_protocol_from_env_vars(Some("tmux-256color"), Some("kitty")),
            None
        );
        assert_eq!(
            kitty_protocol_from_env_vars(Some("xterm-kitty"), Some("tmux")),
            None
        );
        assert_eq!(
            kitty_protocol_from_env_vars(Some("xterm-256color"), Some("Apple_Terminal")),
            None
        );
    }
}
