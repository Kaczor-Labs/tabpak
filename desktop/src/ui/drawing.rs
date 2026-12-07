//! Drawing pieces the window shares: lines of quickRS's type, notices, the parts' density strips and the icon.

use std::path::Path;

use eframe::egui::{self, Align2, Color32, Pos2, Rect, pos2, vec2};
use qrs_ui::icons::{self, Icon};
use qrs_ui::paint::{self, Fill};
use qrs_ui::text::{self, Style};
use qrs_ui::theme::t;

use tabpak::host;

pub(super) fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub(super) fn home_short(path: &Path) -> String {
    match path.strip_prefix(host::home()) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

pub(super) fn texture(ctx: &egui::Context, name: &str, jpeg: &[u8]) -> Option<egui::TextureHandle> {
    let img = image::load_from_memory(jpeg).ok()?.to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    let color = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
    Some(ctx.load_texture(name, color, egui::TextureOptions::LINEAR))
}

/// A section's label, in quickRS's small capitals.
pub(super) fn caption(p: &egui::Painter, s: &str, at: Pos2) {
    text::caps(
        p,
        &s.to_uppercase(),
        at,
        11.0,
        t().caption,
        Align2::LEFT_TOP,
        None,
    );
}

pub(super) fn side_caption(p: &egui::Painter, s: &str, at: Pos2) {
    text::caps(
        p,
        &s.to_uppercase(),
        at,
        10.0,
        t().caption,
        Align2::LEFT_TOP,
        None,
    );
}

/// `s` on one line of `max_w`: what doesn't fit is cut from the middle, so names that differ at the end stay apart.
pub(super) fn line_mid(
    p: &egui::Painter,
    s: &str,
    at: Pos2,
    size: f32,
    weight: u16,
    color: Color32,
    max_w: f32,
) -> Rect {
    let st = Style::new(size, weight, color);
    let chars: Vec<char> = s.chars().collect();
    let mut shown = s.to_string();
    let mut cut = 0;
    while text::width(p.ctx(), &shown, st) > max_w && cut + 4 < chars.len() {
        cut += 1;
        let keep = chars.len() - cut;
        let head = keep * 3 / 5;
        shown = format!(
            "{}\u{2026}{}",
            chars[..head].iter().collect::<String>().trim_end(),
            chars[chars.len() - (keep - head)..]
                .iter()
                .collect::<String>()
                .trim_start()
        );
    }
    text::draw(p, &shown, at, Align2::LEFT_TOP, st, None)
}

/// Songsterr's part names divide player and gear with a bar, which reads as a letter here.
pub(super) fn part_label(name: &str) -> String {
    name.replace(" | ", " / ")
}

pub(super) fn line(
    p: &egui::Painter,
    s: &str,
    at: Pos2,
    size: f32,
    weight: u16,
    color: Color32,
    max_w: f32,
) -> Rect {
    let st = Style::new(size, weight, color);
    text::draw(
        p,
        &text::fit(p.ctx(), s, st, max_w),
        at,
        Align2::LEFT_TOP,
        st,
        None,
    )
}

/// Lines of `s` wrapped to `max_w`, drawn from `at`; returns the y under them.
pub(super) fn para(
    p: &egui::Painter,
    s: &str,
    at: Pos2,
    size: f32,
    color: Color32,
    max_w: f32,
) -> f32 {
    let st = Style::new(size, 500, color);
    let mut y = at.y;
    for l in text::wrap(p.ctx(), s, st, max_w) {
        text::draw(p, &l, pos2(at.x, y), Align2::LEFT_TOP, st, None);
        y += text::line_height(p.ctx(), st) + 3.0;
    }
    y
}

/// One message in the middle of the stage: a mark, what happened, and what to do about it.
pub(super) fn notice(
    p: &egui::Painter,
    r: Rect,
    icon: Icon,
    tint: Color32,
    title: &str,
    about: &str,
) {
    let th = t();
    let c = pos2(r.center().x, r.min.y + r.height() * 0.36);
    let disc = Rect::from_center_size(c, vec2(72.0, 72.0));
    paint::inset(p, disc, Some(36.0), 4.0, Fill::Base);
    icons::icon(p, icon, c, 28.0, tint);
    let w = r.width().min(520.0);
    let st = Style::new(18.0, 800, th.text);
    let mut y = c.y + 58.0;
    for l in text::wrap(p.ctx(), title, st, w) {
        text::draw(p, &l, pos2(c.x, y), Align2::CENTER_TOP, st, None);
        y += text::line_height(p.ctx(), st) + 3.0;
    }
    let st = Style::new(13.0, 500, th.caption);
    y += 6.0;
    for l in text::wrap(p.ctx(), about, st, w) {
        text::draw(p, &l, pos2(c.x, y), Align2::CENTER_TOP, st, None);
        y += text::line_height(p.ctx(), st) + 3.0;
    }
}

/// A song's measures as a strip of bars: tall where the part is busy, flat where it rests.
pub(super) fn density_strip(p: &egui::Painter, rect: Rect, density: &[f32], lit: bool) {
    let th = t();
    let bars = ((rect.width() / 3.0) as usize).max(1);
    let color = if lit { th.accent } else { th.text_3 };
    for b in 0..bars {
        let (from, to) = (
            b * density.len() / bars,
            ((b + 1) * density.len() / bars).max(b * density.len() / bars + 1),
        );
        let level = density
            .get(from..to.min(density.len()))
            .unwrap_or(&[])
            .iter()
            .copied()
            .fold(0.0f32, f32::max);
        let x = rect.min.x + b as f32 * 3.0;
        if level <= 0.0 {
            p.rect_filled(
                Rect::from_min_size(pos2(x, rect.max.y - 1.0), vec2(2.0, 1.0)),
                0.0,
                th.unlit,
            );
        } else {
            let h = (rect.height() * (0.25 + 0.75 * level)).round();
            p.rect_filled(
                Rect::from_min_size(pos2(x, rect.max.y - h), vec2(2.0, h)),
                1.0,
                color,
            );
        }
    }
}

/// Tabpak's icon as the app bundles it.
fn icon() -> Option<image::DynamicImage> {
    image::load_from_memory(include_bytes!("../../../assets/icon.png")).ok()
}

/// The icon for the window's title bar and the taskbar.
pub fn window_icon() -> egui::IconData {
    icon()
        .map(|img| {
            let img = img.to_rgba8();
            egui::IconData {
                width: img.width(),
                height: img.height(),
                rgba: img.into_raw(),
            }
        })
        .unwrap_or_default()
}

/// The icon's plate without the margin macOS wants around it, for the sidebar's name plate.
pub(super) fn logo(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let plate = icon()?
        .crop_imm(100, 100, 824, 824)
        .resize(176, 176, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    Some(ctx.load_texture(
        "logo",
        egui::ColorImage::from_rgba_unmultiplied(
            [plate.width() as usize, plate.height() as usize],
            plate.as_raw(),
        ),
        egui::TextureOptions::LINEAR,
    ))
}
