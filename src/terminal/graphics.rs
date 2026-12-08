use std::borrow::Cow;
use std::cell::RefCell;
use std::env;
use std::io::{self, IsTerminal, Read, Write};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crossterm::terminal;
use fast_image_resize as fr;
use image::{DynamicImage, RgbaImage};
use ratatui::Frame;
use ratatui::buffer::CellDiffOption;
use ratatui::layout::{Rect, Size};
use ratatui::widgets::Clear;
use ratatui_image::picker::cap_parser::{Parser, QueryStdioOptions, Response};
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

fn query_picker(
    blacklist_protocols: Vec<ProtocolType>,
    window_cell_px: Option<(u16, u16)>,
) -> Picker {
    if io::stdin().is_terminal() {
        query_stdio_picker(blacklist_protocols)
    } else {
        query_tty_picker(blacklist_protocols, window_cell_px)
    }
}

fn query_stdio_picker(blacklist_protocols: Vec<ProtocolType>) -> Picker {
    let options = QueryStdioOptions {
        timeout: STDIO_PROBE_TIMEOUT,
        blacklist_protocols,
        ..QueryStdioOptions::default()
    };
    Picker::from_query_stdio_with_options(options).unwrap_or_else(|_| Picker::halfblocks())
}

enum TtyProbeMessage {
    Busy,
    Done(Vec<Response>),
}

fn open_controlling_tty() -> io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
    }
    #[cfg(windows)]
    {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("CONIN$")
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "controlling TTY probing is unsupported on this platform",
        ))
    }
}

fn read_tty_probe_responses(
    mut reader: impl Read,
    mut on_chunk: impl FnMut() -> bool,
) -> Vec<Response> {
    let mut parser = Parser::new();
    let mut responses = Vec::new();
    let mut buf = [0_u8; 64];
    'read_loop: loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(read) => {
                if !on_chunk() {
                    return Vec::new();
                }
                for &byte in &buf[..read] {
                    let more = parser.push(char::from(byte));
                    if more.iter().any(|resp| matches!(resp, Response::Status)) {
                        responses.extend(
                            more.into_iter()
                                .filter(|resp| !matches!(resp, Response::Status)),
                        );
                        break 'read_loop;
                    }
                    responses.extend(more);
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    responses
}

fn query_tty_picker(
    blacklist_protocols: Vec<ProtocolType>,
    window_cell_px: Option<(u16, u16)>,
) -> Picker {
    let fallback_cell_px = window_cell_px.unwrap_or((10, 20));
    #[allow(deprecated)]
    let mut picker = Picker::from_fontsize(fallback_cell_px.into());
    if !io::stdout().is_terminal() {
        return picker;
    }

    // Open the controlling TTY before writing query sequences so non-TTY runs never leak escapes.
    let Ok(tty_file) = open_controlling_tty() else {
        return picker;
    };

    let is_tmux = env::var("TERM").is_ok_and(|term| term.starts_with("tmux"))
        || env::var("TERM_PROGRAM").is_ok_and(|term_program| term_program == "tmux");
    let is_wezterm = env::var("WEZTERM_EXECUTABLE").is_ok_and(|s| !s.is_empty());
    let is_konsole = env::var("KONSOLE_VERSION").is_ok_and(|s| !s.is_empty());
    let effective_blacklist = if is_wezterm || is_konsole {
        vec![ProtocolType::Kitty, ProtocolType::Sixel]
    } else {
        blacklist_protocols
    };

    let query = Parser::query(
        is_tmux,
        QueryStdioOptions {
            timeout: STDIO_PROBE_TIMEOUT,
            blacklist_protocols: effective_blacklist,
            ..QueryStdioOptions::default()
        },
    );

    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut stdout = io::stdout();
        if stdout.write_all(query.as_bytes()).is_err() || stdout.flush().is_err() {
            return;
        }
        let responses =
            read_tty_probe_responses(tty_file, || tx.send(TtyProbeMessage::Busy).is_ok());
        let _ = tx.send(TtyProbeMessage::Done(responses));
    });

    let deadline = Instant::now() + STDIO_PROBE_TIMEOUT;
    let responses = loop {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return picker;
        };
        if remaining.is_zero() {
            return picker;
        }
        match rx.recv_timeout(remaining) {
            Ok(TtyProbeMessage::Busy) => continue,
            Ok(TtyProbeMessage::Done(responses)) => break responses,
            Err(_) => return picker,
        }
    };

    let (probed_proto, probed_cell_px) = interpret_tty_probe_responses(&responses);
    if window_cell_px.is_none()
        && let Some(cell_px) = probed_cell_px
        && cell_px != fallback_cell_px
    {
        #[allow(deprecated)]
        {
            picker = Picker::from_fontsize(cell_px.into());
        }
    }
    if let Some(proto) = probed_proto {
        picker.set_protocol_type(proto);
    }
    picker
}

fn interpret_tty_probe_responses(
    responses: &[Response],
) -> (Option<ProtocolType>, Option<(u16, u16)>) {
    let mut proto = None;
    let mut cell_px = None;
    for response in responses {
        match response {
            Response::Kitty => {
                proto = Some(ProtocolType::Kitty);
            }
            Response::Sixel => {
                if proto.is_none() {
                    proto = Some(ProtocolType::Sixel);
                }
            }
            Response::CellSize(Some((w, h))) if *w > 0 && *h > 0 => {
                cell_px = Some((*w, *h));
            }
            _ => {}
        }
    }
    (proto, cell_px)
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
    let mut picker = match requested.and_then(explicit_protocol_type) {
        None => query_picker(Vec::new(), window_cell_px),
        Some(ProtocolType::Halfblocks) => Picker::halfblocks(),
        Some(protocol_type) => {
            if let Some(cell_px) = window_cell_px {
                return picker_with_cell_size(cell_px, protocol_type);
            }
            let mut queried = query_picker(
                vec![ProtocolType::Kitty, ProtocolType::Sixel],
                window_cell_px,
            );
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
    use ratatui_image::picker::cap_parser::Response;

    use super::{interpret_tty_probe_responses, read_tty_probe_responses};

    #[test]
    fn read_tty_probe_responses_parses_stream_and_stops_at_status() {
        let stream = b"\x1b_Gi=31;OK\x1b\\\x1b[?62;4c\x1b[6;18;9t\x1b[0n\x1b[6;99;99t";
        let responses = read_tty_probe_responses(&stream[..], || true);
        assert_eq!(
            interpret_tty_probe_responses(&responses),
            (Some(ProtocolType::Kitty), Some((9, 18)))
        );

        assert!(read_tty_probe_responses(&b""[..], || true).is_empty());
    }

    #[test]
    fn interpret_tty_probe_responses_prefers_kitty_and_ignores_invalid_cell_sizes() {
        assert_eq!(interpret_tty_probe_responses(&[]), (None, None));

        assert_eq!(
            interpret_tty_probe_responses(&[
                Response::Sixel,
                Response::CellSize(Some((9, 18))),
                Response::Kitty,
                Response::Status,
            ]),
            (Some(ProtocolType::Kitty), Some((9, 18)))
        );

        assert_eq!(
            interpret_tty_probe_responses(&[Response::Sixel, Response::CellSize(Some((8, 16))),]),
            (Some(ProtocolType::Sixel), Some((8, 16)))
        );

        assert_eq!(
            interpret_tty_probe_responses(&[
                Response::CellSize(Some((0, 16))),
                Response::CellSize(None),
            ]),
            (None, None)
        );
    }
}
