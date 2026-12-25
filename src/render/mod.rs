use std::path::{Path, PathBuf};

use ab_glyph::{Font, FontArc, PxScale, ScaleFont};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::{self, FilterType};
use image::{ColorType, Rgb, RgbImage, RgbaImage};
use thiserror::Error;

use crate::config::DisplayConfig;
use crate::types::{KeyState, Rotation};

#[derive(Debug, Error)]
pub enum RenderError {
    #[error("failed to load font {path}: {source}")]
    FontIo {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid font data: {0}")]
    InvalidFont(String),
    #[error("invalid color '{0}'")]
    InvalidColor(String),
    #[error("invalid base64 image payload: {0}")]
    InvalidBase64(#[from] base64::DecodeError),
    #[error("image error: {0}")]
    Image(#[from] image::ImageError),
}

pub struct KeyRenderer {
    width: u32,
    height: u32,
    rotation: Rotation,
    jpeg_quality: u8,
    font: FontArc,
    icons_dir: Option<PathBuf>,
}

impl KeyRenderer {
    pub fn from_config(config: &DisplayConfig) -> Result<Self, RenderError> {
        let font = match &config.font_path {
            Some(path) => {
                let bytes = std::fs::read(path).map_err(|source| RenderError::FontIo {
                    path: path.clone(),
                    source,
                })?;
                FontArc::try_from_vec(bytes)
                    .map_err(|_| RenderError::InvalidFont(path.display().to_string()))?
            }
            None => FontArc::try_from_slice(dejavu::sans::bold())
                .map_err(|_| RenderError::InvalidFont("embedded DejaVu Sans Bold".to_string()))?,
        };

        Ok(Self {
            width: config.width,
            height: config.height,
            rotation: config.rotation,
            jpeg_quality: config.jpeg_quality,
            font,
            icons_dir: config.icons_dir.clone(),
        })
    }

    pub fn render(&self, state: &KeyState) -> Result<Vec<u8>, RenderError> {
        let canvas = if let Some(b64) = state.image_base64.as_deref()
            && !b64.trim().is_empty()
        {
            self.render_base64(b64)?
        } else {
            self.render_declarative(state)?
        };

        let rotated = apply_rotation(canvas, self.rotation);
        encode_jpeg_strip_metadata(&rotated, self.jpeg_quality)
    }

    fn render_base64(&self, raw: &str) -> Result<RgbImage, RenderError> {
        let stripped = match raw.trim().split_once(";base64,") {
            Some((prefix, data)) if prefix.starts_with("data:") => data,
            _ => raw.trim(),
        };
        let bytes = BASE64.decode(stripped)?;
        let decoded = image::load_from_memory(&bytes)?;
        Ok(decoded
            .resize_exact(self.width, self.height, FilterType::Lanczos3)
            .to_rgb8())
    }

    fn render_declarative(&self, state: &KeyState) -> Result<RgbImage, RenderError> {
        let bg = parse_color(state.bg.as_deref().unwrap_or("#000000"))?;
        let fg = parse_color(state.fg.as_deref().unwrap_or("#FFFFFF"))?;

        let mut canvas = RgbImage::from_pixel(self.width, self.height, bg);

        let icon = state.icon.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let label = state.label.as_deref().filter(|s| !s.trim().is_empty());

        match (icon, label) {
            (Some(icon_spec), Some(text)) => {
                let icon_bottom = ((self.height as f32) * 0.56).round() as u32;
                let pad = (self.width.min(self.height) as f32 * 0.08).round() as u32;
                self.draw_icon(
                    &mut canvas,
                    icon_spec,
                    fg,
                    pad,
                    pad,
                    self.width.saturating_sub(pad * 2),
                    icon_bottom.saturating_sub(pad),
                );
                self.draw_label(
                    &mut canvas,
                    text,
                    fg,
                    icon_bottom,
                    self.height.saturating_sub(icon_bottom),
                    true,
                );
            }
            (Some(icon_spec), None) => {
                let pad = (self.width.min(self.height) as f32 * 0.16).round() as u32;
                self.draw_icon(
                    &mut canvas,
                    icon_spec,
                    fg,
                    pad,
                    pad,
                    self.width.saturating_sub(pad * 2),
                    self.height.saturating_sub(pad * 2),
                );
            }
            (None, Some(text)) => {
                self.draw_label(&mut canvas, text, fg, 0, self.height, false);
            }
            (None, None) => {}
        }

        Ok(canvas)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_icon(
        &self,
        canvas: &mut RgbImage,
        icon_spec: &str,
        fg: Rgb<u8>,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
    ) {
        if w == 0 || h == 0 {
            return;
        }

        if let Some(path) = self.resolve_icon_path(icon_spec)
            && let Ok(img) = image::open(&path)
        {
            let resized = img.resize(w, h, FilterType::Lanczos3).to_rgba8();
            let ox = x + (w.saturating_sub(resized.width())) / 2;
            let oy = y + (h.saturating_sub(resized.height())) / 2;
            blend_rgba_onto_rgb(canvas, &resized, ox, oy);
            return;
        }

        if draw_builtin_icon(canvas, icon_spec, fg, x, y, w, h) {
            return;
        }

        // Fallback: render icon_spec string as a large centered glyph/label in the icon box.
        self.draw_text_in_box(canvas, icon_spec, fg, x, y, w, h, h as f32 * 0.9);
    }

    fn resolve_icon_path(&self, icon_spec: &str) -> Option<PathBuf> {
        let direct = Path::new(icon_spec);
        if direct.is_file() {
            return Some(direct.to_path_buf());
        }
        if let Some(dir) = &self.icons_dir {
            let joined = dir.join(icon_spec);
            if joined.is_file() {
                return Some(joined);
            }
        }
        None
    }

    fn draw_label(
        &self,
        canvas: &mut RgbImage,
        text: &str,
        fg: Rgb<u8>,
        region_y: u32,
        region_h: u32,
        has_icon: bool,
    ) {
        let pad_x = (self.width as f32 * 0.06).round().max(2.0) as u32;
        let pad_y = (self.height as f32 * 0.04).round().max(1.0) as u32;
        let box_w = self.width.saturating_sub(pad_x * 2);
        let box_h = region_h.saturating_sub(pad_y * 2);
        let max_px = if has_icon {
            (self.height as f32) * 0.25
        } else {
            (self.height as f32) * 0.34
        };
        self.draw_text_in_box(canvas, text, fg, pad_x, region_y + pad_y, box_w, box_h, max_px);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_in_box(
        &self,
        canvas: &mut RgbImage,
        text: &str,
        fg: Rgb<u8>,
        box_x: u32,
        box_y: u32,
        box_w: u32,
        box_h: u32,
        max_px: f32,
    ) {
        if box_w == 0 || box_h == 0 || text.trim().is_empty() {
            return;
        }

        let min_px = 8.0_f32;
        let start_px = max_px.max(min_px);
        let max_width = box_w as f32;
        let max_height = box_h as f32;

        let mut chosen_size = min_px;
        let mut chosen_lines = wrap_lines(&self.font, text, min_px, max_width);

        let mut size = start_px;
        while size >= min_px {
            let lines = wrap_lines(&self.font, text, size, max_width);
            let scaled = self.font.as_scaled(PxScale::from(size));
            let line_height = (scaled.ascent() - scaled.descent()).max(size) * 1.1;
            let total_h = line_height * lines.len() as f32;
            let fits_width = lines
                .iter()
                .all(|line| measure_line_width(&self.font, line, size) <= max_width);

            if fits_width && total_h <= max_height {
                chosen_size = size;
                chosen_lines = lines;
                break;
            }

            if (size - min_px).abs() < f32::EPSILON {
                chosen_size = min_px;
                chosen_lines = lines;
                break;
            }
            size = (size - 1.0).max(min_px);
        }

        let scaled = self.font.as_scaled(PxScale::from(chosen_size));
        let ascent = scaled.ascent();
        let line_height = (ascent - scaled.descent()).max(chosen_size) * 1.1;
        let total_h = line_height * chosen_lines.len() as f32;
        let top_y = box_y as f32 + ((max_height - total_h) * 0.5).max(0.0);

        for (line_idx, line) in chosen_lines.iter().enumerate() {
            let line_w = measure_line_width(&self.font, line, chosen_size);
            let mut cursor_x = box_x as f32 + ((max_width - line_w) * 0.5).max(0.0);
            let baseline_y = top_y + line_idx as f32 * line_height + ascent;

            let mut prev_glyph = None;
            for ch in line.chars() {
                let glyph_id = self.font.glyph_id(ch);
                if let Some(prev) = prev_glyph {
                    cursor_x += scaled.kern(prev, glyph_id);
                }
                let glyph = glyph_id.with_scale_and_position(
                    PxScale::from(chosen_size),
                    ab_glyph::point(cursor_x, baseline_y),
                );
                if let Some(outlined) = self.font.outline_glyph(glyph) {
                    let bounds = outlined.px_bounds();
                    outlined.draw(|gx, gy, coverage| {
                        let px = bounds.min.x as i32 + gx as i32;
                        let py = bounds.min.y as i32 + gy as i32;
                        if px >= 0
                            && py >= 0
                            && (px as u32) < canvas.width()
                            && (py as u32) < canvas.height()
                        {
                            blend_pixel(canvas, px as u32, py as u32, fg, coverage);
                        }
                    });
                }
                cursor_x += scaled.h_advance(glyph_id);
                prev_glyph = Some(glyph_id);
            }
        }
    }
}

fn apply_rotation(image: RgbImage, rotation: Rotation) -> RgbImage {
    match rotation {
        Rotation::Rot0 => image,
        Rotation::Rot90 => imageops::rotate90(&image),
        Rotation::Rot180 => imageops::rotate180(&image),
        Rotation::Rot270 => imageops::rotate270(&image),
    }
}

fn encode_jpeg_strip_metadata(image: &RgbImage, quality: u8) -> Result<Vec<u8>, RenderError> {
    let mut buf = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut buf, quality);
    encoder.encode(
        image.as_raw(),
        image.width(),
        image.height(),
        ColorType::Rgb8.into(),
    )?;
    Ok(buf)
}

fn measure_line_width(font: &FontArc, text: &str, px: f32) -> f32 {
    let scaled = font.as_scaled(PxScale::from(px));
    let mut width = 0.0_f32;
    let mut prev = None;
    for ch in text.chars() {
        let gid = font.glyph_id(ch);
        if let Some(p) = prev {
            width += scaled.kern(p, gid);
        }
        width += scaled.h_advance(gid);
        prev = Some(gid);
    }
    width
}

fn wrap_lines(font: &FontArc, text: &str, px: f32, max_width: f32) -> Vec<String> {
    let mut lines = Vec::new();
    for raw_line in text.split('\n') {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut current = String::new();
        for word in trimmed.split_whitespace() {
            let candidate = if current.is_empty() {
                word.to_string()
            } else {
                format!("{current} {word}")
            };
            if current.is_empty() || measure_line_width(font, &candidate, px) <= max_width {
                current = candidate;
            } else {
                lines.push(current);
                current = word.to_string();
            }
        }
        if !current.is_empty() {
            lines.push(current);
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn blend_pixel(canvas: &mut RgbImage, x: u32, y: u32, fg: Rgb<u8>, alpha: f32) {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let bg = canvas.get_pixel(x, y);
    let inv = 1.0 - a;
    let r = (f32::from(bg[0]) * inv + f32::from(fg[0]) * a).round() as u8;
    let g = (f32::from(bg[1]) * inv + f32::from(fg[1]) * a).round() as u8;
    let b = (f32::from(bg[2]) * inv + f32::from(fg[2]) * a).round() as u8;
    canvas.put_pixel(x, y, Rgb([r, g, b]));
}

fn blend_rgba_onto_rgb(canvas: &mut RgbImage, overlay: &RgbaImage, ox: u32, oy: u32) {
    for (x, y, px) in overlay.enumerate_pixels() {
        let dx = ox + x;
        let dy = oy + y;
        if dx < canvas.width() && dy < canvas.height() {
            blend_pixel(
                canvas,
                dx,
                dy,
                Rgb([px[0], px[1], px[2]]),
                f32::from(px[3]) / 255.0,
            );
        }
    }
}

pub fn parse_color(spec: &str) -> Result<Rgb<u8>, RenderError> {
    let s = spec.trim();
    if let Some(hex) = s.strip_prefix('#') {
        return match hex.len() {
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16)
                    .map_err(|_| RenderError::InvalidColor(spec.to_string()))?;
                let g = u8::from_str_radix(&hex[2..4], 16)
                    .map_err(|_| RenderError::InvalidColor(spec.to_string()))?;
                let b = u8::from_str_radix(&hex[4..6], 16)
                    .map_err(|_| RenderError::InvalidColor(spec.to_string()))?;
                Ok(Rgb([r, g, b]))
            }
            3 => {
                let nibble = |i: usize| -> Result<u8, RenderError> {
                    let v = u8::from_str_radix(&hex[i..i + 1], 16)
                        .map_err(|_| RenderError::InvalidColor(spec.to_string()))?;
                    Ok(v * 17)
                };
                Ok(Rgb([nibble(0)?, nibble(1)?, nibble(2)?]))
            }
            _ => Err(RenderError::InvalidColor(spec.to_string())),
        };
    }

    match s.to_ascii_lowercase().as_str() {
        "black" => Ok(Rgb([0, 0, 0])),
        "white" => Ok(Rgb([255, 255, 255])),
        "red" => Ok(Rgb([220, 38, 38])),
        "green" => Ok(Rgb([34, 197, 94])),
        "blue" => Ok(Rgb([37, 99, 235])),
        "yellow" => Ok(Rgb([234, 179, 8])),
        "cyan" => Ok(Rgb([6, 182, 212])),
        "magenta" => Ok(Rgb([217, 70, 239])),
        "gray" | "grey" => Ok(Rgb([107, 114, 128])),
        "orange" => Ok(Rgb([249, 115, 22])),
        "purple" => Ok(Rgb([147, 51, 234])),
        _ => Err(RenderError::InvalidColor(spec.to_string())),
    }
}

fn fill_rect(canvas: &mut RgbImage, x0: f32, y0: f32, x1: f32, y1: f32, color: Rgb<u8>) {
    let min_x = x0.floor().max(0.0) as u32;
    let min_y = y0.floor().max(0.0) as u32;
    let max_x = x1.ceil().min(canvas.width() as f32) as u32;
    let max_y = y1.ceil().min(canvas.height() as f32) as u32;
    for y in min_y..max_y {
        for x in min_x..max_x {
            canvas.put_pixel(x, y, color);
        }
    }
}

fn fill_circle(canvas: &mut RgbImage, cx: f32, cy: f32, r: f32, color: Rgb<u8>) {
    let min_x = (cx - r - 1.0).floor().max(0.0) as u32;
    let min_y = (cy - r - 1.0).floor().max(0.0) as u32;
    let max_x = (cx + r + 1.0).ceil().min(canvas.width() as f32) as u32;
    let max_y = (cy + r + 1.0).ceil().min(canvas.height() as f32) as u32;
    for y in min_y..max_y {
        for x in min_x..max_x {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            let cov = (r + 0.5 - dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_pixel(canvas, x, y, color, cov);
            }
        }
    }
}

fn fill_triangle(
    canvas: &mut RgbImage,
    a: (f32, f32),
    b: (f32, f32),
    c: (f32, f32),
    color: Rgb<u8>,
) {
    let min_x = a.0.min(b.0).min(c.0).floor().max(0.0) as u32;
    let max_x = a.0.max(b.0).max(c.0).ceil().min(canvas.width() as f32) as u32;
    let min_y = a.1.min(b.1).min(c.1).floor().max(0.0) as u32;
    let max_y = a.1.max(b.1).max(c.1).ceil().min(canvas.height() as f32) as u32;

    let edge = |p: (f32, f32), q: (f32, f32), r: (f32, f32)| -> f32 {
        (r.0 - p.0) * (q.1 - p.1) - (r.1 - p.1) * (q.0 - p.0)
    };

    for y in min_y..max_y {
        for x in min_x..max_x {
            let p = (x as f32 + 0.5, y as f32 + 0.5);
            let d1 = edge(a, b, p);
            let d2 = edge(b, c, p);
            let d3 = edge(c, a, p);
            let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
            let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
            if !(has_neg && has_pos) {
                canvas.put_pixel(x, y, color);
            }
        }
    }
}

fn draw_line(
    canvas: &mut RgbImage,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    thickness: f32,
    color: Rgb<u8>,
) {
    let min_x = (x0.min(x1) - thickness).floor().max(0.0) as u32;
    let max_x = (x0.max(x1) + thickness).ceil().min(canvas.width() as f32) as u32;
    let min_y = (y0.min(y1) - thickness).floor().max(0.0) as u32;
    let max_y = (y0.max(y1) + thickness).ceil().min(canvas.height() as f32) as u32;
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len_sq = dx * dx + dy * dy;
    let half = thickness * 0.5;

    for y in min_y..max_y {
        for x in min_x..max_x {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let t = if len_sq > 0.0 {
                (((px - x0) * dx + (py - y0) * dy) / len_sq).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let proj_x = x0 + t * dx;
            let proj_y = y0 + t * dy;
            let dist = ((px - proj_x).powi(2) + (py - proj_y).powi(2)).sqrt();
            let cov = (half + 0.5 - dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_pixel(canvas, x, y, color, cov);
            }
        }
    }
}

fn draw_builtin_icon(
    canvas: &mut RgbImage,
    name: &str,
    fg: Rgb<u8>,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
) -> bool {
    let side = w.min(h) as f32;
    let ox = x as f32 + (w as f32 - side) * 0.5;
    let oy = y as f32 + (h as f32 - side) * 0.5;
    let cx = ox + side * 0.5;
    let cy = oy + side * 0.5;
    let stroke = (side * 0.14).max(2.0);

    match name.to_ascii_lowercase().as_str() {
        "play" => {
            fill_triangle(
                canvas,
                (ox + side * 0.22, oy + side * 0.12),
                (ox + side * 0.22, oy + side * 0.88),
                (ox + side * 0.86, cy),
                fg,
            );
            true
        }
        "pause" => {
            fill_rect(
                canvas,
                ox + side * 0.2,
                oy + side * 0.14,
                ox + side * 0.42,
                oy + side * 0.86,
                fg,
            );
            fill_rect(
                canvas,
                ox + side * 0.58,
                oy + side * 0.14,
                ox + side * 0.8,
                oy + side * 0.86,
                fg,
            );
            true
        }
        "stop" => {
            fill_rect(
                canvas,
                ox + side * 0.18,
                oy + side * 0.18,
                ox + side * 0.82,
                oy + side * 0.82,
                fg,
            );
            true
        }
        "record" => {
            fill_circle(canvas, cx, cy, side * 0.34, fg);
            true
        }
        "mic" => {
            fill_rect(
                canvas,
                cx - side * 0.14,
                oy + side * 0.12,
                cx + side * 0.14,
                oy + side * 0.56,
                fg,
            );
            fill_circle(canvas, cx, oy + side * 0.18, side * 0.14, fg);
            fill_circle(canvas, cx, oy + side * 0.54, side * 0.14, fg);
            draw_line(
                canvas,
                cx,
                oy + side * 0.68,
                cx,
                oy + side * 0.88,
                stroke,
                fg,
            );
            draw_line(
                canvas,
                cx - side * 0.22,
                oy + side * 0.88,
                cx + side * 0.22,
                oy + side * 0.88,
                stroke,
                fg,
            );
            true
        }
        "mute" | "cross" => {
            draw_line(
                canvas,
                ox + side * 0.2,
                oy + side * 0.2,
                ox + side * 0.8,
                oy + side * 0.8,
                stroke,
                fg,
            );
            draw_line(
                canvas,
                ox + side * 0.8,
                oy + side * 0.2,
                ox + side * 0.2,
                oy + side * 0.8,
                stroke,
                fg,
            );
            true
        }
        "check" => {
            draw_line(
                canvas,
                ox + side * 0.15,
                oy + side * 0.52,
                ox + side * 0.4,
                oy + side * 0.78,
                stroke,
                fg,
            );
            draw_line(
                canvas,
                ox + side * 0.4,
                oy + side * 0.78,
                ox + side * 0.86,
                oy + side * 0.24,
                stroke,
                fg,
            );
            true
        }
        "volume" => {
            fill_rect(
                canvas,
                ox + side * 0.12,
                cy - side * 0.16,
                ox + side * 0.34,
                cy + side * 0.16,
                fg,
            );
            fill_triangle(
                canvas,
                (ox + side * 0.28, cy),
                (ox + side * 0.58, oy + side * 0.16),
                (ox + side * 0.58, oy + side * 0.84),
                fg,
            );
            draw_line(
                canvas,
                ox + side * 0.74,
                cy - side * 0.22,
                ox + side * 0.74,
                cy + side * 0.22,
                stroke * 0.8,
                fg,
            );
            draw_line(
                canvas,
                ox + side * 0.88,
                cy - side * 0.34,
                ox + side * 0.88,
                cy + side * 0.34,
                stroke * 0.8,
                fg,
            );
            true
        }
        "home" => {
            fill_triangle(
                canvas,
                (cx, oy + side * 0.12),
                (ox + side * 0.1, oy + side * 0.52),
                (ox + side * 0.9, oy + side * 0.52),
                fg,
            );
            fill_rect(
                canvas,
                ox + side * 0.24,
                oy + side * 0.5,
                ox + side * 0.76,
                oy + side * 0.88,
                fg,
            );
            true
        }
        "power" => {
            draw_line(
                canvas,
                cx,
                oy + side * 0.12,
                cx,
                oy + side * 0.52,
                stroke,
                fg,
            );
            draw_line(
                canvas,
                cx - side * 0.28,
                oy + side * 0.34,
                cx - side * 0.32,
                oy + side * 0.68,
                stroke,
                fg,
            );
            draw_line(
                canvas,
                cx - side * 0.32,
                oy + side * 0.68,
                cx,
                oy + side * 0.84,
                stroke,
                fg,
            );
            draw_line(
                canvas,
                cx,
                oy + side * 0.84,
                cx + side * 0.32,
                oy + side * 0.68,
                stroke,
                fg,
            );
            draw_line(
                canvas,
                cx + side * 0.32,
                oy + side * 0.68,
                cx + side * 0.28,
                oy + side * 0.34,
                stroke,
                fg,
            );
            true
        }
        "up" => {
            fill_triangle(
                canvas,
                (cx, oy + side * 0.16),
                (ox + side * 0.16, oy + side * 0.82),
                (ox + side * 0.84, oy + side * 0.82),
                fg,
            );
            true
        }
        "down" => {
            fill_triangle(
                canvas,
                (cx, oy + side * 0.84),
                (ox + side * 0.16, oy + side * 0.18),
                (ox + side * 0.84, oy + side * 0.18),
                fg,
            );
            true
        }
        "left" => {
            fill_triangle(
                canvas,
                (ox + side * 0.16, cy),
                (ox + side * 0.82, oy + side * 0.16),
                (ox + side * 0.82, oy + side * 0.84),
                fg,
            );
            true
        }
        "right" => {
            fill_triangle(
                canvas,
                (ox + side * 0.84, cy),
                (ox + side * 0.18, oy + side * 0.16),
                (ox + side * 0.18, oy + side * 0.84),
                fg,
            );
            true
        }
        "refresh" => {
            draw_line(
                canvas,
                cx - side * 0.3,
                cy - side * 0.2,
                cx + side * 0.2,
                cy - side * 0.2,
                stroke,
                fg,
            );
            draw_line(
                canvas,
                cx + side * 0.2,
                cy - side * 0.2,
                cx + side * 0.2,
                cy + side * 0.2,
                stroke,
                fg,
            );
            draw_line(
                canvas,
                cx + side * 0.2,
                cy + side * 0.2,
                cx - side * 0.2,
                cy + side * 0.2,
                stroke,
                fg,
            );
            fill_triangle(
                canvas,
                (ox + side * 0.12, cy + side * 0.2),
                (ox + side * 0.34, cy + side * 0.04),
                (ox + side * 0.34, cy + side * 0.36),
                fg,
            );
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::GenericImageView;

    fn renderer_with(width: u32, height: u32, rotation: Rotation) -> KeyRenderer {
        let cfg = DisplayConfig {
            width,
            height,
            rotation,
            jpeg_quality: 90,
            font_path: None,
            icons_dir: None,
        };
        KeyRenderer::from_config(&cfg).unwrap()
    }

    fn contains_jpeg_app1_exif(bytes: &[u8]) -> bool {
        bytes.windows(2).any(|w| w == [0xFF, 0xE1])
    }

    #[test]
    fn renders_declarative_label_and_background_to_64x64_jpeg() {
        let r = renderer_with(64, 64, Rotation::Rot0);
        let state = KeyState {
            label: Some("BUILD".to_string()),
            bg: Some("#102030".to_string()),
            fg: Some("#FFFFFF".to_string()),
            icon: None,
            image_base64: None,
        };
        let jpeg = r.render(&state).unwrap();
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
        assert!(!contains_jpeg_app1_exif(&jpeg));

        let decoded = image::load_from_memory(&jpeg).unwrap();
        assert_eq!(decoded.dimensions(), (64, 64));

        let rgb = decoded.to_rgb8();
        let corner = *rgb.get_pixel(0, 0);
        let bright_pixels = rgb
            .pixels()
            .filter(|p| p[0] > 180 && p[1] > 180 && p[2] > 180)
            .count();
        assert!(corner[0] < 40 && corner[2] < 80, "unexpected corner color: {corner:?}");
        assert!(bright_pixels > 20, "expected rendered label pixels, found {bright_pixels}");
    }

    #[test]
    fn applies_rotation_before_encoding() {
        let r = renderer_with(80, 60, Rotation::Rot90);
        let state = KeyState {
            label: Some("ROT".to_string()),
            bg: Some("blue".to_string()),
            fg: Some("white".to_string()),
            ..KeyState::default()
        };
        let jpeg = r.render(&state).unwrap();
        let decoded = image::load_from_memory(&jpeg).unwrap();
        assert_eq!(decoded.dimensions(), (60, 80));
    }

    #[test]
    fn image_base64_resizes_and_strips_exif_app1() {
        // Build a 120x120 JPEG and inject a synthetic EXIF APP1 segment (FF E1).
        let src = RgbImage::from_pixel(120, 120, Rgb([200, 40, 20]));
        let raw_jpeg = encode_jpeg_strip_metadata(&src, 85).unwrap();
        let mut with_exif = Vec::with_capacity(raw_jpeg.len() + 16);
        with_exif.extend_from_slice(&raw_jpeg[..2]); // SOI
        with_exif.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x0C]); // APP1 length 12
        with_exif.extend_from_slice(b"Exif\0\0test");
        with_exif.extend_from_slice(&raw_jpeg[2..]);
        assert!(contains_jpeg_app1_exif(&with_exif));

        let b64 = format!("data:image/jpeg;base64,{}", BASE64.encode(&with_exif));
        let r = renderer_with(64, 64, Rotation::Rot90);
        let state = KeyState {
            image_base64: Some(b64),
            ..KeyState::default()
        };
        let out = r.render(&state).unwrap();
        assert!(!contains_jpeg_app1_exif(&out), "EXIF APP1 marker leaked into output");
        let decoded = image::load_from_memory(&out).unwrap();
        assert_eq!(decoded.dimensions(), (64, 64));
    }

    #[test]
    fn renders_builtin_icon_with_label() {
        let r = renderer_with(64, 64, Rotation::Rot0);
        let state = KeyState {
            label: Some("REC".to_string()),
            bg: Some("#111111".to_string()),
            fg: Some("#FF3333".to_string()),
            icon: Some("record".to_string()),
            image_base64: None,
        };
        let jpeg = r.render(&state).unwrap();
        let decoded = image::load_from_memory(&jpeg).unwrap();
        assert_eq!(decoded.dimensions(), (64, 64));
        let red_pixels = decoded
            .to_rgb8()
            .pixels()
            .filter(|p| p[0] > 180 && p[1] < 100)
            .count();
        assert!(red_pixels > 100, "expected icon+label red pixels, got {red_pixels}");
    }

    #[test]
    fn empty_state_renders_solid_black_jpeg() {
        let r = renderer_with(64, 64, Rotation::Rot90);
        let jpeg = r.render(&KeyState::default()).unwrap();
        let decoded = image::load_from_memory(&jpeg).unwrap();
        assert_eq!(decoded.dimensions(), (64, 64));
        assert!(decoded.to_rgb8().pixels().all(|p| p[0] < 5 && p[1] < 5 && p[2] < 5));
    }
}
