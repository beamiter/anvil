//! Emphasize automatic JVide status markers without changing tab geometry.
//! The label itself stays intact for search, tooltips and assistive technology.
use gtk::{gdk, glib, graphene, pango, prelude::*, subclass::prelude::*};
use relm4::gtk;
use unicode_segmentation::UnicodeSegmentation;

struct Compact {
    marker: pango::Layout,
    file: Option<(i32, pango::Layout)>,
}

// Only the already visible automatic title can supply a status. No markup
// from the shell is interpreted and the filename never enters the description.
#[derive(Clone, Copy)]
struct Status<'a> {
    mark: &'static str,
    file: Option<&'a str>,
}

impl<'a> Status<'a> {
    fn read(title: &'a str, custom: bool) -> Option<Self> {
        if custom {
            return None;
        }
        if let Some(dirty) = crate::jvide_title::shell(title) {
            return Some(Self {
                mark: if dirty { "[SH*]" } else { "[SH]" },
                file: None,
            });
        }
        let (mark, file) = crate::jvide_title::parts(title)?;
        crate::jvide_title::public_file(file).then_some(Self {
            mark,
            file: Some(file),
        })
    }

    fn hint(self) -> &'static str {
        match self.mark {
            "[+] " => "Unsaved changes in this file",
            "[*] " => "Unsaved changes in another file",
            "[RO] " => "Read-only file",
            "[E] " => "Terminal error in this file",
            "[W] " => "Terminal warning in this file",
            "[E+] " => "Terminal error in this file · Unsaved changes here",
            "[W+] " => "Terminal warning in this file · Unsaved changes here",
            "[E*] " => "Terminal error in this file · Unsaved changes in another file",
            "[W*] " => "Terminal warning in this file · Unsaved changes in another file",
            "[SH]" => "Embedded shell",
            "[SH*]" => "Embedded shell · Unsaved changes in a file",
            _ => "",
        }
    }

    // A light tab strip and a dark sidebar can share one GTK theme. Use
    // the label's own foreground, including the active/hover styles, to
    // choose the accent. The text itself always keeps its native color.
    fn accent(self, ink: gdk::RGBA) -> Option<gdk::RGBA> {
        let light_text = 0.2126 * ink.red() + 0.7152 * ink.green() + 0.0722 * ink.blue() > 0.5;
        let (light, dark) = match self.mark {
            "[E] " | "[E+] " | "[E*] " => (0xff90a0, 0xb72542),
            "[W] " | "[W+] " | "[W*] " => (0xffc56b, 0x965000),
            "[+] " | "[*] " | "[SH*]" => (0x8bc0ff, 0x215cc5),
            _ => return None,
        };
        let rgb = if light_text { light } else { dark };
        let channel = |shift| ((rgb >> shift) & 255) as f32 / 255.0;
        Some(gdk::RGBA::new(channel(16), channel(8), channel(0), 1.0))
    }
}

pub(crate) fn status_description(title: &str, custom: bool) -> Option<&'static str> {
    Status::read(title, custom)
        .filter(|s| !s.mark.is_empty())
        .map(Status::hint)
}

pub(crate) fn status_tooltip(title: &str, custom: bool) -> Option<String> {
    if let Some(hint) = status_description(title, custom) {
        return Some(format!("{title}\n{hint}"));
    }
    (!custom
        && crate::jvide_title::parts(title)
            .is_some_and(|(_, name)| !crate::jvide_title::public_file(name)))
    .then(|| "JVide".into())
}

// Prefer the first filename budget that fits, then the clearest marker.
// At the smallest allocations, preserve the clearest marker that fits alone.
fn marker_for_width(
    mark: &str,
    width: i32,
    reserves: &[i32],
    measure: impl Fn(&str) -> i32,
) -> Option<(&'static str, i32)> {
    let choices: &[&str] = match mark {
        "[+] " => &["[+]", "+"],
        "[*] " => &["[*]", "*"],
        "[RO] " => &["[RO]", "RO", "R"],
        "[E] " => &["[E]", "E"],
        "[W] " => &["[W]", "W"],
        "[E+] " => &["[E+]", "E+"],
        "[W+] " => &["[W+]", "W+"],
        "[E*] " => &["[E*]", "E*"],
        "[W*] " => &["[W*]", "W*"],
        "[SH]" => &["[SH]", "SH", "S"],
        "[SH*]" => &["[SH*]", "SH*", "S*", "*"],
        _ => return None,
    };
    let mut best = None;
    let mut rank = usize::MAX;
    for &choice in choices {
        let size = measure(choice);
        if size <= width {
            let budget = reserves.iter().take_while(|&&n| size + n > width).count();
            if budget < rank {
                rank = budget;
                best = Some((choice, size));
                if rank == 0 {
                    break;
                }
            }
        }
    }
    // Never drop the severity just to make the extension fit. Only fall
    // back to the edit symbol when even the two-glyph form won't fit.
    best.or_else(|| {
        let edit = match mark {
            "[E+] " | "[W+] " => "+",
            "[E*] " | "[W*] " => "*",
            _ => return None,
        };
        let size = measure(edit);
        (size <= width).then_some((edit, size))
    })
}

fn compact(label: &gtk::Label, status: Status<'_>, width: i32) -> Option<Compact> {
    let Status { mark, file } = status;
    let marker = label.create_pango_layout(None);
    let measure = |text: &str| {
        marker.set_text(text);
        marker.size().0
    };
    let Some(file) = file else {
        // Shell titles never carry a filename. Keep the star even at one glyph.
        let (text, _) = marker_for_width(mark, width, &[], measure)?;
        marker.set_text(text);
        return Some(Compact { marker, file: None });
    };
    let gap = if mark.is_empty() { 0 } else { measure(" ") };
    let (text, size, name) = fit_file(mark, file, width, gap, measure)?;
    marker.set_text(text);
    let file = name.map(|name| (size + gap, label.create_pango_layout(Some(&name))));
    Some(Compact { marker, file })
}

// The public title is bounded to 48 Unicode scalars. Measure the actual
// shaped text, cutting only between graphemes, even for a one-letter tab.
fn fit_file(
    mark: &str,
    file: &str,
    width: i32,
    gap: i32,
    measure: impl Fn(&str) -> i32,
) -> Option<(&'static str, i32, Option<String>)> {
    let file = file.trim();
    let first = file.graphemes(true).next()?;
    let suffix = file
        .grapheme_indices(true)
        .rfind(|&(i, g)| i > 0 && g == "." && i + 1 < file.len())
        .map_or("", |(i, _)| &file[i..]);
    let full = measure(file);
    let with_suffix = measure(&format!("{first}…{suffix}"));
    let with_dots = measure(&format!("{first}…"));
    let initial = measure(first);
    let reserves = [full, with_suffix, with_dots, initial].map(|n| gap + n);
    let (text, size) = if mark.is_empty() {
        if initial > width {
            return None;
        }
        ("", 0)
    } else {
        marker_for_width(mark, width, &reserves, &measure)?
    };
    let available = width - size - gap;
    let name = if full <= available {
        Some(file.to_owned())
    } else if with_suffix <= available || with_dots <= available {
        // A leading ellipsis plus an extension would hide which file is open.
        let suffix = if with_suffix <= available { suffix } else { "" };
        let stem = &file[..file.len() - suffix.len()];
        let ends: Vec<_> = stem
            .grapheme_indices(true)
            .skip(1)
            .map(|(i, _)| i)
            .collect();
        let candidate = |end| format!("{}…{suffix}", &stem[..end]);
        let count = ends.partition_point(|&i| measure(&candidate(i)) <= available);
        let end = ends[..count].last().copied().unwrap_or(first.len());
        Some(candidate(end))
    } else {
        (initial <= available).then(|| first.to_owned())
    };
    Some((text, size, name))
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct TabTitle {
        pub(super) custom: std::cell::Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for TabTitle {
        const NAME: &'static str = "AnvilJVideTabTitle";
        type Type = super::TabTitle;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for TabTitle {}
    impl BoxImpl for TabTitle {}
    impl WidgetImpl for TabTitle {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let Some(label) = widget.first_child().and_downcast::<gtk::Label>() else {
                return self.parent_snapshot(snapshot);
            };
            if !label.get_visible() || label.ellipsize() != pango::EllipsizeMode::Middle {
                return self.parent_snapshot(snapshot);
            }
            let title = label.text();
            let Some((status, short)) = widget.presentation(&label, &title) else {
                return self.parent_snapshot(snapshot);
            };
            let accent = status.accent(label.color());
            if short.is_none() && accent.is_none() {
                return self.parent_snapshot(snapshot);
            }
            let (x, y) = label.layout_offsets();
            let Some(origin) =
                label.compute_point(&*widget, &graphene::Point::new(x as f32, y as f32))
            else {
                return self.parent_snapshot(snapshot);
            };
            let layout = label.layout();
            let baseline = layout.baseline();
            let scale = pango::SCALE as f32;
            if let Some(color) = accent {
                // Underline just the marker, including a single remaining
                // glyph on very narrow tabs. Pango offsets are UTF-8 bytes.
                let (start, end) = if let Some(short) = &short {
                    (0, short.marker.size().0)
                } else {
                    let start = "JVide ".len() as i32;
                    let end = start + status.mark.trim_end().len() as i32;
                    let last = layout.index_to_pos(end - 1);
                    (layout.index_to_pos(start).x(), last.x() + last.width())
                };
                let x = origin.x() + start as f32 / scale;
                // Large fonts can put the bottom of a bracket well below
                // the baseline. Leave one logical pixel below the actual ink.
                let text = short.as_ref().map_or(&layout, |short| &short.marker);
                let ink = text.pixel_extents().0;
                let top = origin.y() + (baseline - text.baseline()) as f32 / scale;
                let y = top.round() + (ink.y() + ink.height() + 1) as f32;
                let width = (end - start) as f32 / scale;
                if width > 0.0 && y < widget.height() as f32 {
                    let height = 2.0_f32.min(widget.height() as f32 - y);
                    snapshot.append_color(&color, &graphene::Rect::new(x, y, width, height));
                }
            }
            let Some(short) = short else {
                return self.parent_snapshot(snapshot);
            };
            let paint = |offset: i32, layout: &pango::Layout| {
                snapshot.save();
                snapshot.translate(&graphene::Point::new(
                    origin.x() + offset as f32 / scale,
                    origin.y() + (baseline - layout.baseline()) as f32 / scale,
                ));
                snapshot.append_layout(layout, &label.color());
                snapshot.restore();
            };
            paint(0, &short.marker);
            if let Some((offset, tail)) = short.file {
                paint(offset, &tail);
            }
        }
    }
}

glib::wrapper! {
    pub struct TabTitle(ObjectSubclass<imp::TabTitle>)
        @extends gtk::Widget, gtk::Box,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl TabTitle {
    pub(crate) fn new() -> Self {
        glib::Object::new()
    }

    pub(crate) fn set_custom_title(&self, custom: bool) {
        if self.imp().custom.replace(custom) != custom {
            self.queue_draw();
        }
    }

    fn custom(&self) -> bool {
        self.imp().custom.get()
    }

    fn presentation<'a>(
        &self,
        label: &gtk::Label,
        title: &'a str,
    ) -> Option<(Status<'a>, Option<Compact>)> {
        let status = Status::read(title, self.custom())?;
        let layout = label.layout();
        let short = if layout.is_ellipsized() {
            // No status decoration on an ellipsis if even one glyph won't fit.
            Some(compact(label, status, layout.width())?)
        } else {
            None
        };
        Some((status, short))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_help_follows_only_public_automatic_titles() {
        for (marker, hint) in [
            ("[+]", "Unsaved changes in this file"),
            ("[*]", "Unsaved changes in another file"),
            ("[RO]", "Read-only file"),
            ("[E]", "Terminal error in this file"),
            ("[W]", "Terminal warning in this file"),
            ("[E+]", "Terminal error in this file · Unsaved changes here"),
            (
                "[W+]",
                "Terminal warning in this file · Unsaved changes here",
            ),
            (
                "[E*]",
                "Terminal error in this file · Unsaved changes in another file",
            ),
            (
                "[W*]",
                "Terminal warning in this file · Unsaved changes in another file",
            ),
        ] {
            let title = format!("JVide {marker} · 源码.rs");
            assert_eq!(
                status_tooltip(&title, false),
                Some(format!("{title}\n{hint}"))
            );
            assert_eq!(status_description(&title, false), Some(hint));
            assert_eq!(status_description(&title, true), None);
            assert_eq!(status_tooltip(&title, true), None);
        }
        for (title, hint) in [
            ("JVide [SH]", "Embedded shell"),
            ("JVide [SH*]", "Embedded shell · Unsaved changes in a file"),
        ] {
            assert_eq!(
                status_tooltip(title, false),
                Some(format!("{title}\n{hint}"))
            );
            assert_eq!(status_description(title, false), Some(hint));
            assert_eq!(status_description(title, true), None);
            assert_eq!(status_tooltip(title, true), None);
        }
        for title in [
            "Private",
            "JVide [SH] · src/file.rs",
            "JVide [sh]",
            "JVide · file",
            "JVide [E] [W] · file",
            "Shell [E] · file",
        ] {
            assert_eq!(status_description(title, false), None);
            assert_eq!(status_tooltip(title, false), None);
        }
        for title in [
            "JVide [E] · .env",
            "JVide [W] · dir/file",
            "JVide [E+] · id_rsa",
            "JVide [W*] · .env",
        ] {
            assert_eq!(status_description(title, false), None);
            assert_eq!(status_tooltip(title, false).as_deref(), Some("JVide"));
        }
    }

    #[test]
    fn status_accents_follow_the_tab_foreground() {
        let accent = |title: &str, ink| Status::read(title, false).unwrap().accent(ink);
        for ink in [gdk::RGBA::WHITE, gdk::RGBA::BLACK] {
            let error = accent("JVide [E] · f", ink).unwrap();
            let warning = accent("JVide [W] · f", ink).unwrap();
            let edit = accent("JVide [SH*]", ink).unwrap();
            assert!(error.red() > error.green() && error.green() < warning.green());
            assert!(warning.red() > warning.green() && warning.green() > warning.blue());
            assert!(edit.blue() > edit.red());
            for change in ["+", "*"] {
                assert_eq!(accent(&format!("JVide [E{change}] · f"), ink), Some(error));
                assert_eq!(
                    accent(&format!("JVide [W{change}] · f"), ink),
                    Some(warning)
                );
            }
            for title in ["JVide [+] · f", "JVide [*] · f"] {
                assert_eq!(accent(title, ink), Some(edit));
            }
            for title in ["JVide [SH]", "JVide [RO] · f"] {
                assert_eq!(accent(title, ink), None);
            }
        }
        for title in ["JVide [E] · f", "JVide [W] · f", "JVide [SH*]"] {
            let light = accent(title, gdk::RGBA::WHITE).unwrap();
            let dark = accent(title, gdk::RGBA::BLACK).unwrap();
            assert!(light.green() > dark.green());
        }
    }

    #[test]
    fn narrow_files_keep_a_distinct_initial_before_the_extension() {
        let fit = |mark: &str, file, width| {
            let gap = i32::from(!mark.is_empty());
            let (marker, _, name) =
                fit_file(mark, file, width, gap, |s| s.graphemes(true).count() as i32).unwrap();
            (marker, name.unwrap_or_default())
        };
        for (file, first) in [
            ("cart_items.py", "c"),
            ("tax_items.py", "t"),
            ("订单归档记录.py", "订"),
            ("e\u{301}ditions.py", "e\u{301}"),
            ("👩‍💻notes.py", "👩‍💻"),
        ] {
            let short = format!("{first}….py");
            assert_eq!(fit("[E+] ", file, 10), ("[E+]", short.clone()));
            assert_eq!(fit("[E+] ", file, 8), ("E+", short.clone()));
            assert_eq!(fit("", file, 5), ("", short));
            assert_eq!(fit("[W*] ", file, 5), ("W*", format!("{first}…")));
            assert_eq!(fit("[W*] ", file, 4), ("W*", first.to_owned()));
            assert_eq!(fit("[W*] ", file, 3), ("W*", String::new()));
        }
        assert_eq!(fit("[+] ", "main.rs", 9), ("+", "main.rs".into()));
        assert_eq!(fit("", "unicode.d.ts", 8).1, "unic….ts");
        assert_eq!(fit("", "Makefile", 5).1, "Make…");
        assert_eq!(fit("", "cart.unusuallylong", 4).1, "car…");
        assert!(Status::read("JVide · cart.py", true).is_none());
        assert!(Status::read("JVide · .hidden", false).is_none());
    }

    #[test]
    fn preserves_extension_before_falling_back_to_marker_only() {
        let fit = |mark, width, reserve| {
            marker_for_width(mark, width, &[reserve], |text| text.len() as i32)
                .map(|(text, _)| text)
        };
        assert_eq!(fit("[RO] ", 9, 5), Some("[RO]"));
        assert_eq!(fit("[RO] ", 7, 5), Some("RO"));
        assert_eq!(fit("[RO] ", 6, 5), Some("R"));
        assert_eq!(fit("[RO] ", 4, 5), Some("[RO]"));
        assert_eq!(fit("[RO] ", 2, 5), Some("RO"));
        assert_eq!(fit("[RO] ", 1, 5), Some("R"));
        assert_eq!(fit("[+] ", 1, 5), Some("+"));
        assert_eq!(fit("[*] ", 1, 5), Some("*"));
        assert_eq!(fit("[E] ", 8, 5), Some("[E]"));
        assert_eq!(fit("[W] ", 6, 5), Some("W"));
        assert_eq!(fit("[E] ", 1, 5), Some("E"));
        assert_eq!(fit("[W] ", 1, 5), Some("W"));
        for mark in ["[E+] ", "[W+] ", "[E*] ", "[W*] "] {
            assert_eq!(fit(mark, 9, 5), Some(&mark[..4]));
            assert_eq!(fit(mark, 7, 5), Some(&mark[1..3]));
            assert_eq!(fit(mark, 3, 2), Some(&mark[1..3]));
            assert_eq!(fit(mark, 1, 5), Some(&mark[2..3]));
            assert_eq!(fit(mark, 0, 0), None);
        }
        assert_eq!(fit("[SH]", 1, 0), Some("S"));
        assert_eq!(fit("[SH*]", 0, 0), None);
        assert_eq!(fit("[SH*]", 1, 0), Some("*"));
        assert_eq!(fit("[SH*]", 2, 0), Some("S*"));
        assert_eq!(fit("[SH*]", 3, 0), Some("SH*"));
        assert_eq!(fit("[+] ", 0, 5), None);
        assert_eq!(fit("", 8, 5), None);
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn narrow_jvide_tabs_preserve_status_and_the_public_label() {
        gtk::init().expect("GTK display");
        let label = gtk::Label::new(None);
        label.set_ellipsize(pango::EllipsizeMode::Middle);
        label.set_hexpand(true);
        label.set_xalign(0.0);
        let slot = TabTitle::new();
        slot.append(&label);
        let fit = |width| {
            slot.allocate(width, 40, -1, None);
            slot.presentation(&label, &label.text())
                .and_then(|(_, short)| short)
        };
        let pixels = |text: &str| label.create_pango_layout(Some(text)).pixel_size().0;
        let underline = || {
            let snapshot = gtk::Snapshot::new();
            slot.imp().snapshot(&snapshot);
            let node = snapshot.to_node()?;
            let first = node
                .downcast_ref::<gtk::gsk::ContainerNode>()
                .map_or_else(|| node.clone(), |nodes| nodes.child(0));
            first
                .downcast_ref::<gtk::gsk::ColorNode>()
                .map(|_| first.bounds())
        };
        for marker in [
            "[+]", "[*]", "[RO]", "[E]", "[W]", "[E+]", "[W+]", "[E*]", "[W*]",
        ] {
            let title = format!("JVide {marker} · 订单明细归档记录长文件名.rs");
            label.set_text(&title);
            let width = pixels(&format!("{marker} 订….rs"));
            let short = fit(width).unwrap();
            assert_eq!(short.marker.text(), marker);
            assert_eq!(underline().is_some(), marker != "[RO]");
            let (offset, file) = short.file.unwrap();
            assert!(offset + file.size().0 <= width * pango::SCALE);
            assert!(file.text().starts_with('订'));
            assert!(file.text().ends_with("….rs"));
            if marker.starts_with("[E") || marker.starts_with("[W") {
                let pair = &marker[1..marker.len() - 1];
                let bare = fit(pixels(pair)).unwrap();
                assert_eq!(bare.marker.text(), pair);
                assert!(bare.file.is_none());
                let symbol = &pair[pair.len() - 1..];
                let tiny = fit(pixels(symbol)).unwrap();
                assert_eq!(tiny.marker.text(), symbol);
                assert!(tiny.file.is_none());
                let status = Status::read(&title, false).unwrap();
                assert!(compact(&label, status, pango::SCALE).is_none());
                assert!(underline().is_some());
            }
            assert_eq!(label.text(), title);
            assert!(fit(pixels(&title) + 2).is_none());
            if marker != "[RO]" {
                let line = underline().unwrap();
                assert!(line.x() > 0.0);
                assert!(line.x() + line.width() < pixels(&title) as f32);
            }
        }
        for (title, forms) in [
            ("JVide [SH]", &["[SH]", "SH", "S"][..]),
            ("JVide [SH*]", &["[SH*]", "SH*", "S*", "*"][..]),
        ] {
            label.set_text(title);
            for &form in forms {
                let short = fit(pixels(form)).unwrap();
                assert_eq!(short.marker.text(), form);
                assert!(short.file.is_none());
                assert_eq!(underline().is_some(), title == "JVide [SH*]");
            }
            assert_eq!(label.text(), title);
            assert!(fit(pixels(title) + 2).is_none());
            assert_eq!(underline().is_some(), title == "JVide [SH*]");
        }
        slot.set_custom_title(true);
        assert!(fit(pixels("SH*")).is_none());
        assert!(underline().is_none());
        slot.set_custom_title(false);
        assert!(fit(pixels("SH*")).is_some());
        label.set_text("Private");
        assert!(fit(20).is_none());
        label.set_text("Shell · something else");
        assert!(fit(20).is_none());
    }
}
