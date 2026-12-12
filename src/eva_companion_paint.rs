//! Toolkit-independent Pango markup. Shared by the GTK label and native offscreen QA.
use eva_character_atlas as atlas;
use std::fmt::Write;
pub fn markup(frame: &atlas::Frame, skin: atlas::Skin, high_contrast: bool) -> String {
    markup_on_surface(frame, skin, high_contrast, false)
}

pub fn surface_color(color: [u8; 3], high_contrast: bool, light: bool) -> [u8; 3] {
    if light && high_contrast {
        [24, 40, 60]
    } else if light {
        color.map(|value| (u16::from(value) * 2 / 5) as u8)
    } else {
        color
    }
}

pub fn markup_on_surface(
    frame: &atlas::Frame,
    skin: atlas::Skin,
    high_contrast: bool,
    light: bool,
) -> String {
    markup_on_surface_at_size(frame, skin, high_contrast, light, 7000)
}

pub fn markup_on_surface_at_size(
    frame: &atlas::Frame,
    skin: atlas::Skin,
    high_contrast: bool,
    light: bool,
    size: u32,
) -> String {
    let mut out = format!("<span font_family=\"monospace\" size=\"{size}\">");
    let palette = skin.palette(high_contrast);
    for (row, line) in frame.cells.chunks(frame.width).enumerate() {
        if row > 0 {
            out.push('\n');
        }
        for run in line.chunk_by(|a, b| a.ink == b.ink) {
            let [r, g, b] = surface_color(palette.color(run[0].ink), high_contrast, light);
            let _ = write!(out, "<span foreground=\"#{r:02x}{g:02x}{b:02x}\">");
            for cell in run {
                match cell.glyph {
                    '&' => out.push_str("&amp;"),
                    '<' => out.push_str("&lt;"),
                    '>' => out.push_str("&gt;"),
                    '"' => out.push_str("&quot;"),
                    '\'' => out.push_str("&apos;"),
                    glyph => out.push(glyph),
                }
            }
            out.push_str("</span>");
        }
    }
    out.push_str("</span>");
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn light_canvas_inks_keep_dark_detail_and_dark_canvas_palette_is_unchanged() {
        for skin in atlas::Skin::ALL {
            for ink in [atlas::Ink::Outline, atlas::Ink::Face, atlas::Ink::Accent] {
                let original = skin.palette(false).color(ink);
                assert_eq!(surface_color(original, false, false), original);
                assert!(surface_color(original, false, true)
                    .iter()
                    .all(|c| *c <= 102));
                assert_eq!(surface_color(original, true, true), [24, 40, 60]);
            }
        }
    }
    #[test]
    fn all_skins_poses_have_native_safe_markup() {
        for skin in atlas::Skin::ALL {
            for pose in atlas::Pose::ALL {
                let f = atlas::sample(atlas::Request::new(skin, pose)).unwrap();
                let m = markup(&f, skin, false);
                let runs: usize = f
                    .cells
                    .chunks(f.width)
                    .map(|line| line.chunk_by(|a, b| a.ink == b.ink).count())
                    .sum();
                assert_eq!(m.matches("foreground=").count(), runs);
                assert!(runs < f.cells.len() / 2);
                assert!(!m.contains("<3"));
                assert_eq!(m.lines().count(), f.height);
            }
        }
    }
}
