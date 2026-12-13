//! Measured admission for one native body. Inactive grids have fixed
//! monospace metrics; they do not need frames, timers or live markup.
use super::{
    atlas, compact_body_markup, gtk, host, measured_extent, padded_extent, safe_size, Rect,
};
use gtk::prelude::*;
use host::expressions::BodyGrid;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Tier {
    Full,
    Inset,
    Compact,
    Mini,
    Caption,
    Sketch,
}

type Extent = (i32, i32);
pub(super) type Sizes = [Extent; 6];
pub(super) type Placement = (Rect, Tier);

impl Tier {
    const ORDER: [Self; 6] = [
        Self::Full,
        Self::Inset,
        Self::Compact,
        Self::Mini,
        Self::Caption,
        Self::Sketch,
    ];

    pub(super) fn grid(self) -> Option<BodyGrid> {
        match self {
            Self::Full => Some(BodyGrid::Full),
            Self::Inset | Self::Compact => Some(BodyGrid::Compact),
            Self::Mini => Some(BodyGrid::Mini),
            Self::Caption | Self::Sketch => None,
        }
    }

    pub(super) fn inset(self) -> i32 {
        if self == Self::Inset {
            8
        } else {
            0
        }
    }

    fn size(self) -> u32 {
        if self == Self::Inset {
            9000
        } else {
            7000
        }
    }

    /// The smallest outlines lose definition at 1x. Shape and measure
    /// the same heavier strokes, without increasing the allocated slot.
    fn weight(self, markup: String) -> String {
        if self == Self::Mini {
            format!("<b>{markup}</b>")
        } else {
            markup
        }
    }

    pub(super) fn markup(
        self,
        frame: &atlas::Frame,
        skin: atlas::Skin,
        work: Option<host::TaskStatus>,
        contrast: bool,
        light: bool,
    ) -> String {
        match self {
            Self::Caption => compact_body_markup(skin, work, contrast, light),
            Self::Sketch => compact_body_markup(skin, None, contrast, light),
            _ => self.weight(crate::eva_companion_paint::markup_on_surface_at_size(
                frame,
                skin,
                contrast,
                light,
                self.size(),
            )),
        }
    }
}

/// Keep only the extents and one scratch layout per Pango context. The
/// original sketch and its optional translated caption vary with skin/status.
pub(super) struct Measurements {
    layout: gtk::pango::Layout,
    serial: u32,
    sketch: Option<(atlas::Skin, Option<host::TaskStatus>)>,
    sizes: Sizes,
}

impl Measurements {
    pub(super) fn new(body: &gtk::Label) -> Self {
        Self {
            layout: body.create_pango_layout(None),
            serial: 0,
            sketch: None,
            sizes: [(0, 0); 6],
        }
    }

    pub(super) fn sizes(
        &mut self,
        body: &gtk::Label,
        skin: atlas::Skin,
        work: Option<host::TaskStatus>,
    ) -> Sizes {
        let context = body.pango_context();
        if context != self.layout.context() {
            *self = Self::new(body);
        }
        if self.serial != context.serial() || self.sketch.is_none() {
            self.layout.context_changed();
            for tier in Tier::ORDER {
                let Some(grid) = tier.grid() else { continue };
                let (cols, rows) = grid.dimensions();
                let text = vec!["M".repeat(cols); rows].join("\n");
                self.layout.set_markup(&tier.weight(format!(
                    "<span font_family=\"monospace\" size=\"{}\">{text}</span>",
                    tier.size()
                )));
                self.sizes[tier as usize] =
                    padded_extent(measured_extent(&self.layout), tier.inset());
            }
            self.serial = context.serial();
            self.sketch = None;
        }
        if self.sketch != Some((skin, work)) {
            for tier in [Tier::Sketch, Tier::Caption] {
                let cue = if tier == Tier::Caption { work } else { None };
                self.layout
                    .set_markup(&compact_body_markup(skin, cue, false, false));
                self.sizes[tier as usize] = measured_extent(&self.layout);
            }
            self.sketch = Some((skin, work));
        }
        self.sizes
    }

    /// A nonstandard font can have wider ink than the measured cell box.
    /// Grow the bound and let the next layout pass recheck every exclusion
    /// before showing it. Never paint oversized glyphs across an input area.
    pub(super) fn fits(&mut self, tier: Tier, markup: &str) -> bool {
        self.layout.set_markup(markup);
        let actual = padded_extent(measured_extent(&self.layout), tier.inset());
        let size = &mut self.sizes[tier as usize];
        if actual.0 <= size.0 && actual.1 <= size.1 {
            return true;
        }
        *size = (size.0.max(actual.0), size.1.max(actual.1));
        false
    }
}

pub(super) fn preferred(
    size: Extent,
    exclusions: &[Rect],
    dimensions: Sizes,
    has_work: bool,
) -> Option<Placement> {
    let mut attempted = [(0, 0); 6];
    let mut used = 0;
    for tier in Tier::ORDER {
        if tier == Tier::Caption && !has_work {
            continue;
        }
        let extent = dimensions[tier as usize];
        if attempted[..used].contains(&extent) {
            continue;
        }
        attempted[used] = extent;
        used += 1;
        if let Some(bounds) = safe_size(size, exclusions, extent) {
            return Some((bounds, tier));
        }
    }
    None
}

/// Keep the result at the running body's safe anchor. Only keep a plain
/// sketch if no representation can display the current marker there or
/// elsewhere. All dimensions and protected rectangles are current.
pub(super) fn retain(
    size: Extent,
    exclusions: &[Rect],
    dimensions: Sizes,
    previous: Option<Placement>,
    preferred: Option<Placement>,
) -> Option<Placement> {
    let preferred = preferred?;
    let Some((anchor, tier)) = previous else {
        return Some(preferred);
    };
    if tier == Tier::Sketch && preferred.1 != Tier::Sketch {
        return Some(preferred);
    }
    let (width, height) = dimensions[tier as usize];
    let bounds = Rect {
        x: anchor.x,
        y: anchor.y,
        width: width as f64,
        height: height as f64,
    };
    let viewport = Rect {
        x: 0.,
        y: 0.,
        width: size.0 as f64,
        height: size.1 as f64,
    };
    if viewport.valid()
        && bounds.valid()
        && viewport.contains(bounds)
        && exclusions.len() <= host::MAX_REGIONS
        && exclusions.iter().all(|r| r.valid() && !r.overlaps(bounds))
    {
        Some((bounds, tier))
    } else {
        Some(preferred)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an isolated GTK display"]
    fn all_fixed_grids_fit_their_native_pango_envelope() {
        gtk::init().unwrap();
        let label = gtk::Label::new(None);
        let mut measurements = Measurements::new(&label);
        for skin in atlas::Skin::ALL {
            for tier in Tier::ORDER {
                for (pose, work) in [
                    (atlas::Pose::Idle, None),
                    (atlas::Pose::LookAt, Some(host::TaskStatus::Running)),
                    (atlas::Pose::LookAt, Some(host::TaskStatus::NeedsReview)),
                    (atlas::Pose::GuardFailure, Some(host::TaskStatus::Failed)),
                    (
                        atlas::Pose::CelebrateBriefly,
                        Some(host::TaskStatus::Succeeded),
                    ),
                ] {
                    let sizes = measurements.sizes(&label, skin, work);
                    let mut r = atlas::Request::new(skin, pose);
                    r.motion = atlas::Motion::Full;
                    let f = host::expressions::sample_grid(
                        r,
                        work,
                        tier.grid().unwrap_or(BodyGrid::Mini),
                        true,
                    )
                    .unwrap();
                    let markup = tier.markup(&f, skin, work, false, false);
                    assert_eq!(markup.starts_with("<b>"), tier == Tier::Mini);
                    assert!(
                        measurements.fits(tier, &markup),
                        "{skin:?} {tier:?} {pose:?} {sizes:?}"
                    );
                    label.set_markup(&markup);
                    let (w, h) = sizes[tier as usize];
                    let inset = tier.inset() * 2;
                    assert!(label.measure(gtk::Orientation::Horizontal, -1).0 + inset <= w);
                    assert!(label.measure(gtk::Orientation::Vertical, w - inset).0 + inset <= h);
                }
            }
        }
        let _ = measurements.sizes(&label, atlas::Skin::Cat, None);
        assert!(!measurements.fits(Tier::Mini, &"W".repeat(200)));
        let sizes = measurements.sizes(&label, atlas::Skin::Cat, None);
        assert!(sizes[Tier::Mini as usize].0 > 200);
    }
}
