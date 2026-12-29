//! Shared between Anvil, Forge, Ember and Frost. Hosts own clipping, time and
//! rendering. No font coverage or retained particle state is needed.
use std::f32::consts::{PI, TAU};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WelcomeTheme {
    Aura,
    #[default]
    Winter,
    Christmas,
    Rain,
    Aurora,
    Sakura,
    Ocean,
    Meteors,
    Daylight,
    Dunes,
    Fireflies,
    Orbit,
}

// Keep the label, stable command ID and localized aliases together. All
// palette strings are static so opening a picker needs no formatting pass.
struct SceneName {
    id: &'static str,
    label: &'static str,
    command_id: &'static str,
    command_label: &'static str,
    aliases: &'static [&'static str],
}

impl WelcomeTheme {
    pub const ALL: [Self; 12] = [
        Self::Aura,
        Self::Winter,
        Self::Christmas,
        Self::Rain,
        Self::Aurora,
        Self::Sakura,
        Self::Ocean,
        Self::Meteors,
        Self::Daylight,
        Self::Dunes,
        Self::Fireflies,
        Self::Orbit,
    ];

    /// The welcome gallery and command palette share one cyclic order.
    pub fn offset(self, step: isize) -> Self {
        let index = Self::ALL
            .iter()
            .position(|t| *t == self)
            .expect("registered theme");
        let n = Self::ALL.len();
        Self::ALL[(index + step.rem_euclid(n as isize) as usize) % n]
    }

    fn name(self) -> &'static SceneName {
        macro_rules! scene {
            ($id:literal, $label:literal, $zh:literal $(, $alias:literal)*) => {
                &SceneName {
                    id: $id,
                    label: $label,
                    command_id: concat!("wallpaper:", $id),
                    command_label: concat!("Wallpaper · ", $label, " · ", $zh),
                    aliases: &[$zh, $($alias),*],
                }
            };
        }
        match self {
            Self::Aura => scene!("aura", "Aura", "光晕"),
            Self::Winter => scene!("winter", "Winter", "冬雪", "冬日", "冬季"),
            Self::Christmas => scene!("christmas", "Christmas", "圣诞", "圣诞节"),
            Self::Rain => scene!("rain", "Rain", "雨夜", "雨幕"),
            Self::Aurora => scene!("aurora", "Aurora", "极光", "北极光"),
            Self::Sakura => scene!("sakura", "Sakura", "樱花"),
            Self::Ocean => scene!("ocean", "Ocean", "深海", "海洋"),
            Self::Meteors => scene!("meteors", "Meteors", "流星雨", "流星"),
            Self::Daylight => scene!("daylight", "Daylight", "日光", "昼夜"),
            Self::Dunes => scene!("dunes", "Dunes", "沙丘"),
            Self::Fireflies => scene!("fireflies", "Fireflies", "萤火虫", "萤火"),
            Self::Orbit => scene!("orbit", "Orbit", "星轨", "轨道"),
        }
    }

    pub fn label(self) -> &'static str {
        self.name().label
    }
    pub fn as_str(self) -> &'static str {
        self.name().id
    }
    pub fn command_id(self) -> &'static str {
        self.name().command_id
    }
    pub fn command_label(self) -> &'static str {
        self.name().command_label
    }
    pub fn chinese_name(self) -> &'static str {
        self.name().aliases[0]
    }
    pub fn command_aliases(self) -> &'static [&'static str] {
        self.name().aliases
    }

    /// Strict, interactive lookup. The configuration fallback in from_id
    /// must never activate Winter for an unrecognized picker input.
    pub fn from_name(name: &str) -> Option<Self> {
        let name = name.trim();
        Self::ALL.into_iter().find(|theme| {
            name.eq_ignore_ascii_case(theme.as_str()) || theme.command_aliases().contains(&name)
        })
    }

    fn wallpaper_value(query: &str) -> Option<&str> {
        let (field, value) = query.trim().split_once([':', '：'])?;
        (field.eq_ignore_ascii_case("wallpaper") || field == "壁纸").then(|| value.trim())
    }

    /// None delegates to ordinary command ranking. Some("") lists the
    /// gallery. An unknown prefixed name stays scoped to an empty gallery.
    pub fn palette_query(query: &str) -> Option<&str> {
        if let Some(value) = Self::wallpaper_value(query) {
            return (!["toggle", "motion", "next", "previous", "show", "hide"]
                .iter()
                .any(|s| value.eq_ignore_ascii_case(s)))
            .then_some(value);
        }
        let raw = query.trim();
        Self::from_name(raw).map(|_| raw)
    }

    pub fn matches_query(self, needle: &str) -> bool {
        let needle = needle.trim();
        needle.is_empty()
            || self
                .as_str()
                .as_bytes()
                .windows(needle.len())
                .any(|part| part.eq_ignore_ascii_case(needle.as_bytes()))
            || self
                .command_aliases()
                .iter()
                .any(|alias| alias.contains(needle))
    }

    pub fn visibility_query(query: &str) -> Option<bool> {
        let query = query.trim();
        let value = Self::wallpaper_value(query);
        if query == "显示壁纸"
            || query.eq_ignore_ascii_case("show wallpaper")
            || value.is_some_and(|v| v.eq_ignore_ascii_case("show"))
        {
            Some(true)
        } else if query == "隐藏壁纸"
            || query.eq_ignore_ascii_case("hide wallpaper")
            || value.is_some_and(|v| v.eq_ignore_ascii_case("hide"))
        {
            Some(false)
        } else {
            None
        }
    }

    pub fn from_id(id: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|t| t.as_str() == id)
            .unwrap_or_default()
    }
}

impl serde::Serialize for WelcomeTheme {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> serde::Deserialize<'de> for WelcomeTheme {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(|id| Self::from_id(&id))
    }
}

type Point = [f32; 2];
type Color = [u8; 4];

/// Logical pixels, top-left origin. Straight alpha, round line caps.
#[derive(Debug, PartialEq)]
pub enum Shape {
    Circle(Point, f32, Color),
    Glow(Point, f32, Color),
    Triangle([Point; 3], Color),
    /// Linear gradient from the first pair of vertices to the second pair.
    Quad([Point; 4], [Color; 2]),
    Line([Point; 2], f32, Color),
}
use Shape::*;
#[path = "landscapes.rs"]
mod landscapes;

/// Geometry is always relative to this pane. Only Daylight has a time-dependent
/// background. Its minute is part of the host's raster cache key.
#[derive(Clone, Copy, Debug)]
pub struct Scene {
    pub theme: WelcomeTheme,
    pub seconds: f64,
    pub working: bool,
    pub pointer: Option<Point>,
    pub minute: u16,
}

fn local_minute() -> u16 {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    #[cfg(any(unix, windows))]
    {
        let time = timestamp as libc::time_t;
        let mut out = std::mem::MaybeUninit::<libc::tm>::uninit();
        // SAFETY: both APIs write to the caller-owned tm, and success
        // initializes it. The input timestamp remains valid throughout.
        unsafe {
            #[cfg(unix)]
            let valid = !libc::localtime_r(&time, out.as_mut_ptr()).is_null();
            #[cfg(windows)]
            let valid = libc::localtime_s(out.as_mut_ptr(), &time) == 0;
            if valid {
                let t = out.assume_init();
                return (t.tm_hour * 60 + t.tm_min) as u16;
            }
        }
    }
    ((timestamp / 60) % 1440) as u16
}

impl Scene {
    pub fn new(theme: WelcomeTheme, seconds: f64, working: bool, pointer: Option<Point>) -> Self {
        Self {
            theme,
            seconds,
            working,
            pointer,
            minute: if theme == WelcomeTheme::Daylight {
                local_minute()
            } else {
                0
            },
        }
    }

    pub fn draw(self, width: f32, height: f32, mut emit: impl FnMut(Shape)) {
        self.background(width, height, &mut emit);
        self.foreground(width, height, emit);
    }

    pub fn background(self, width: f32, height: f32, mut emit: impl FnMut(Shape)) {
        if width < 1. || height < 1. {
            return;
        }
        match self.theme {
            WelcomeTheme::Aura => (),
            WelcomeTheme::Winter | WelcomeTheme::Christmas => {
                draw_background(self.theme, width, height, emit)
            }
            _ => landscapes::background(self, width, height, &mut emit),
        }
    }

    pub fn foreground(self, width: f32, height: f32, mut emit: impl FnMut(Shape)) {
        if width < 1. || height < 1. {
            return;
        }
        match self.theme {
            WelcomeTheme::Aura => draw_aura(
                width,
                height,
                self.seconds.rem_euclid(38.4) as f32,
                self.working,
                self.pointer,
                emit,
            ),
            WelcomeTheme::Winter | WelcomeTheme::Christmas => {
                seasonal_foreground(self, width, height, emit)
            }
            _ => landscapes::foreground(self, width, height, &mut emit),
        }
    }
}

// Resolve a repeating movement before converting to logical pixels. An f32
// uptime loses even 30 Hz steps after a week. Fractional harmonics in the
// snow and aurora repeat after 100 turns.
fn travel(seconds: f64, speed: f32, span: f32) -> f32 {
    (seconds * f64::from(speed)).rem_euclid(f64::from(span)) as f32
}
fn angle(seconds: f64, rate: f32) -> f32 {
    (seconds * f64::from(rate)).rem_euclid(std::f64::consts::TAU * 100.) as f32
}

/// Offset each particle as a unit. Displacement falls smoothly to zero at
/// both the pointer and the outside of the breeze, preserving its silhouette.
fn breeze([x, y]: Point, mouse: Option<Point>, scale: f32, depth: f32) -> Point {
    let Some([mx, my]) = mouse else { return [x, y] };
    let (dx, dy) = (x - mx, y - my);
    let d2 = (dx * dx + dy * dy) / (132. * scale).powi(2);
    if d2 >= 1. {
        return [x, y];
    }
    let push = (1. - d2).powi(3) * (0.7 + depth * 1.7);
    [x + (dx + dy * 0.24) * push, y + (dy - dx * 0.24) * push]
}

// A stable distribution keeps the same flakes when a window is resized.
fn sample(index: u32) -> f32 {
    let x = index.wrapping_mul(0x9e3779b9);
    let hash = (x ^ (x >> 16)).wrapping_mul(0x85ebca6b);
    (hash >> 8) as f32 / 16_777_216.0
}

/// Slow in and out with zero velocity at both turning points. Pulse, orbit
/// and highlights share one clock so the animation needs no retained state.
pub fn breath(seconds: f32) -> f32 {
    0.5 - 0.5 * (seconds * TAU / 6.4).cos()
}

fn draw_aura(
    width: f32,
    height: f32,
    seconds: f32,
    working: bool,
    pointer: Option<Point>,
    mut emit: impl FnMut(Shape),
) {
    if width < 1. || height < 1. {
        return;
    }
    let pulse = breath(seconds);
    let drift = seconds * TAU / 38.4;
    let [mx, my] = pointer.unwrap_or([width * 0.5, height * 0.5]);
    let cx = width * 0.5 + ((mx - width * 0.5) * 0.1).clamp(-72., 72.);
    let cy = height * 0.48 + ((my - height * 0.5) * 0.12).clamp(-54., 54.);
    // Place the light sources near the corners, outside the opaque center.
    // Clamp the composition on ultrawide screens and let it contract in splits.
    let rx = (width * 0.38).clamp(372., 510.).min(width * 0.465);
    let ry = (height * 0.39).clamp(238., 336.).min(height * 0.436);
    let scale = (ry / 250.).clamp(0.65, 1.4);
    let radius = rx.min(ry * 1.48) * (0.77 + 0.16 * pulse);
    for (dx, dy, rgb, strength) in [
        (-0.65, -0.52, [48, 206, 255], 0.85),
        (-0.53, 0.55, [72, 102, 255], 1.),
        (0.61, -0.53, [162, 104, 255], 1.),
        (0.62, 0.52, [247, 93, 164], 0.74),
    ] {
        let [r, g, b] = rgb;
        let wave = drift + dx * 2. + dy * 3.;
        let center = [
            cx + rx * (dx + 0.082 * wave.sin()),
            cy + ry * (dy + 0.13 * wave.cos()),
        ];
        let alpha = (92. + 38. * pulse + 16. * wave.cos()) * strength;
        emit(Glow(center, radius, [r, g, b, alpha as u8]));
    }

    if let Some(p) = pointer {
        emit(Glow(
            p,
            148. * scale,
            [115, 185, 255, (54. + 24. * pulse) as u8],
        ));
        emit(Glow(p, 65. * scale, [216, 153, 255, 56]));
    }
    // Two thin, gently tilted orbits. Fade through the crossings instead
    // of rotating the entire ellipse, which would sweep across the controls.
    let segments = if working {
        motion_count(width, height, 136).max(56)
    } else {
        136
    };
    for layer in [0., 1.] {
        let expansion = 0.93 + pulse * 0.061 + layer * 0.035;
        let tilt = 0.13 * (1. - 2. * layer) + 0.038 * drift.sin();
        let point = |a: f32| {
            let (y, x) = a.sin_cos();
            let reach = expansion + 0.018 * (3. * a + drift).sin();
            [cx + rx * reach * x, cy + ry * reach * (y + tilt * x)]
        };
        let mut last = point(0.);
        for i in 1..=segments {
            let a = TAU * i as f32 / segments as f32;
            let next = point(a);
            let shimmer = 0.5 + 0.5 * (2. * a - 2. * drift + layer * PI).cos();
            let alpha =
                (16. + 72. * shimmer * shimmer) * (0.75 + 0.25 * pulse) * (1. - 0.55 * layer);
            let tint = 0.5 + 0.5 * (a - 0.42).cos();
            emit(Line(
                [last, next],
                1.25 * scale,
                [
                    (93. + 146. * tint) as u8,
                    (215. - 72. * tint) as u8,
                    255,
                    alpha as u8,
                ],
            ));
            last = next;
        }
        let a = drift * 2. + layer * PI;
        let accent = if layer == 0. {
            [236, 194, 255]
        } else {
            [145, 224, 255]
        };
        let [r, g, b] = accent;
        emit(Glow(point(a), 26. * scale, [r, g, b, 102]));
        emit(Circle(point(a), 2.8 * scale, [225, 246, 255, 245]));
    }

    // Sparse stationary points give the moving halo a frame of reference.
    for i in 1..=if working {
        motion_count(width, height, 72)
    } else {
        72
    } {
        let x = sample(i) * width;
        let y = sample(i + 223) * height;
        let wave = 0.5 + 0.5 * (3. * drift + i as f32 * 2.4).sin();
        emit(Circle(
            [x, y],
            (0.6 + sample(i + 90) * 0.85) * scale,
            [197, 220, 255, (46. + 109. * wave) as u8],
        ));
    }
    for (i, (dx, dy)) in [
        (-0.87, -0.63),
        (0.77, -0.71),
        (-0.99, 0.33),
        (0.9, 0.67),
        (-0.27, 0.96),
        (0.21, -0.96),
    ]
    .into_iter()
    .enumerate()
    {
        let x = cx + rx * dx;
        let y = cy + ry * dy;
        let twinkle = 0.5 + 0.5 * (6. * drift + i as f32 * 2.3).sin();
        let r = (3.2 + 3.2 * twinkle) * scale;
        let color = [213, 233, 255, (128. + 111. * twinkle) as u8];
        emit(Glow([x, y], r * 3.4, [150, 197, 255, 70]));
        for (u, v) in [(r, 0.), (-r, 0.), (0., r), (0., -r)] {
            emit(Triangle(
                [
                    [x + u, y + v],
                    [x - v * 0.21, y + u * 0.21],
                    [x + v * 0.21, y - u * 0.21],
                ],
                color,
            ));
        }
    }
}

// Scale only the moving details in small workspace panes. Keep the first
// samples in the same order so resizing never reshuffles the entire scene.
fn motion_count(width: f32, height: f32, full: u32) -> u32 {
    let ratio = (width * height / (960. * 540.)).clamp(0.25, 1.);
    (full as f32 * ratio).ceil() as u32
}

fn scene_scale(width: f32, height: f32) -> f32 {
    (height.min(width * 0.72) / 600.0).clamp(0.5, 1.7)
}

const TREE: (f32, f32) = (0.12, 232.);
const GOLD: Color = [255, 226, 158, 255];
const ICE: Color = [215, 246, 255, 255];

fn branches(ground: f32, h: f32) -> impl Iterator<Item = (f32, f32, f32)> {
    (0..4).map(move |level| {
        let y = ground - h + h * level as f32 * 0.19;
        let r = (0.09 + level as f32 * 0.043) * h;
        (y, r, y + h * 0.43)
    })
}

/// The horizon only changes on resize or theme change. Software renderers
/// can cache it independently of the moving particles.
fn draw_background(theme: WelcomeTheme, width: f32, height: f32, mut emit: impl FnMut(Shape)) {
    if theme == WelcomeTheme::Aura || width < 1.0 || height < 1.0 {
        return;
    }
    let festive = theme == WelcomeTheme::Christmas;
    let scale = scene_scale(width, height);
    let ground = height - 44.0 * scale;
    let sky = if festive {
        [7, 26, 39, 255]
    } else {
        [14, 24, 55, 255]
    };
    let light = if festive { GOLD } else { ICE };
    emit(Triangle(
        [[-1., -1.], [width * 2. + 2., -1.], [-1., height * 2. + 2.]],
        sky,
    ));
    for (x, color) in [
        (
            0.12,
            if festive {
                [37, 158, 141, 190]
            } else {
                [73, 166, 223, 206]
            },
        ),
        (
            0.85,
            if festive {
                [244, 146, 79, 124]
            } else {
                [144, 117, 236, 175]
            },
        ),
    ] {
        emit(Glow(
            [width * x, height * 0.76],
            height.max(width * 0.65),
            color,
        ));
    }

    let moon = [width * 0.15, height * 0.19];
    emit(Glow(
        moon,
        112.0 * scale,
        [light[0], light[1], light[2], 78],
    ));
    emit(Circle(moon, 24.0 * scale, light));
    // A few flecks of light sit behind the animated flakes. Keep the
    // translucent layers in the static backdrop, including at reduced motion.
    for i in 0..75 {
        let point = [sample(i + 412) * width, sample(i + 554) * height * 0.44];
        emit(Circle(
            point,
            (0.44 + sample(i + 882)) * scale,
            [213, 238, 255, 149],
        ));
    }

    // Faceted ridges, with one side catching the moonlight.
    let rock = if festive {
        [28, 79, 85, 255]
    } else {
        [61, 87, 141, 255]
    };
    let shade = if festive {
        [20, 57, 70, 255]
    } else {
        [41, 61, 107, 255]
    };
    for (fx, fy) in [
        (0.44, 0.39),
        (0.71, 0.49),
        (0.22, 0.54),
        (0.92, 0.39),
        (0.05, 0.45),
    ] {
        let x = width * fx;
        let y = height * fy;
        let half = width * 0.32;
        let peak = [x, y];
        emit(Triangle(
            [[x - half, height], peak, [x + half, height]],
            rock,
        ));
        emit(Triangle(
            [[x - half * 0.24, height], peak, [x + half, height]],
            shade,
        ));
        emit(Triangle(
            [
                peak,
                [x - half * 0.21, y + (height - y) * 0.21],
                [x - half * 0.04, y + (height - y) * 0.15],
            ],
            [197, 225, 252, 144],
        ));
        emit(Triangle(
            [
                peak,
                [x - half * 0.04, y + (height - y) * 0.15],
                [x + half * 0.13, y + (height - y) * 0.13],
            ],
            [197, 225, 252, 72],
        ));
    }
    emit(Quad(
        [
            [0., height * 0.48],
            [width, height * 0.48],
            [width, ground],
            [0., ground],
        ],
        [[143, 205, 238, 0], [143, 205, 238, 96]],
    ));
    let far = if festive {
        [16, 59, 62, 255]
    } else {
        [29, 54, 94, 255]
    };
    let near = if festive {
        [7, 42, 47, 255]
    } else {
        [14, 35, 69, 255]
    };
    let count = (width / (27. * scale)).clamp(16., 90.) as u32;
    for i in 0..=count {
        let x = i as f32 * width / count as f32;
        let h = (55. + 105. * sample(i + 17)) * scale;
        emit(Triangle(
            [
                [x - h * 0.32, height],
                [x, ground - h],
                [x + h * 0.32, height],
            ],
            far,
        ));
    }
    for (position, size) in [
        (0.23, 124.),
        (0.033, 195.),
        (0.93, 192.),
        (0.995, 258.),
        (0.83, 116.),
        TREE,
    ] {
        let x = position * width;
        let h = size * scale;
        let decorate = festive && position == TREE.0;
        let color = if decorate { [13, 80, 69, 255] } else { near };
        for (y, r, bottom) in branches(ground, h) {
            emit(Triangle([[x - r, bottom], [x, y], [x + r, bottom]], color));
            emit(Triangle(
                [[x - r, bottom], [x, y], [x - r * 0.57, bottom - 0.05 * h]],
                [172, 220, 244, 82],
            ));
            if !decorate {
                emit(Triangle(
                    [
                        [x - r, bottom],
                        [x - r * 0.36, bottom - 0.28 * h],
                        [x - r * 0.48, bottom - 0.13 * h],
                    ],
                    [210, 233, 254, 163],
                ));
                emit(Triangle(
                    [
                        [x + r, bottom],
                        [x + r * 0.39, bottom - 0.27 * h],
                        [x + r * 0.45, bottom - 0.13 * h],
                    ],
                    [153, 201, 245, 127],
                ));
            }
        }
        if decorate {
            let y = ground - h;
            emit(Glow([x, y], 32. * scale, [255, 193, 87, 178]));
            for i in 0..5 {
                let angle = i as f32 * TAU / 5.;
                emit(Line(
                    [
                        [x, y],
                        [x + angle.sin() * 9. * scale, y - angle.cos() * 9. * scale],
                    ],
                    3.6 * scale,
                    light,
                ));
            }
        }
    }

    // The right-hand drift covers the base of the cabin. Place the lit
    // windows clear of the center card and of the reindeer’s path.
    let x = width * 0.855;
    let unit = scale.min(width / 580.);
    let y = height - scale * 53. + unit * 10.;
    let at = |u: f32, v: f32| [x + u * unit, y + v * unit];
    let wood = [53, 40, 65, 255];
    let rect = |u, v, w, h, color| {
        Quad(
            [at(u, v), at(u + w, v), at(u + w, v + h), at(u, v + h)],
            [color; 2],
        )
    };
    emit(rect(-38., -35., 76., 51., wood));
    emit(rect(19., -78., 9., 32., wood));
    emit(rect(17., -79., 13., 4., ICE));
    emit(Triangle(
        [at(-38., -35.), at(-14., -66.), at(10., -35.)],
        wood,
    ));
    emit(Quad(
        [at(-14., -66.), at(22., -66.), at(46., -34.), at(10., -34.)],
        [[215, 235, 255, 255], [130, 174, 216, 255]],
    ));
    emit(Line([at(-43., -32.), at(-14., -66.)], 5. * unit, ICE));
    emit(Line([at(-14., -66.), at(12., -33.)], 5. * unit, ICE));
    for u in [-27., -12., 20.] {
        emit(Glow(at(u + 4., -16.), unit * 23., [255, 157, 59, 158]));
        emit(rect(u, -22., 8., 12., GOLD));
        emit(rect(u, -17., 8., 1., wood));
    }
    let snow = if festive {
        [123, 174, 179, 255]
    } else {
        [151, 182, 225, 255]
    };
    emit(Triangle(
        [
            [0., ground - 24. * scale],
            [width, height],
            [0., height + 64. * scale],
        ],
        snow,
    ));
    emit(Triangle(
        [
            [0., height],
            [width, ground - 18. * scale],
            [width, height + 64. * scale],
        ],
        snow,
    ));
    emit(Triangle(
        [[0., height], [width, ground + 8. * scale], [width, height]],
        [203, 228, 246, 200],
    ));
}

fn seasonal_foreground(scene: Scene, width: f32, height: f32, mut emit: impl FnMut(Shape)) {
    let Scene {
        theme,
        seconds,
        working,
        ..
    } = scene;
    let scale = scene_scale(width, height);
    let festive = theme == WelcomeTheme::Christmas;
    let light = if festive { GOLD } else { ICE };
    let stars = if working {
        motion_count(width, height, 12)
    } else {
        33
    };
    for i in 1..=stars {
        let x = sample(i) * width;
        let y = sample(i + 61) * height * 0.38;
        let r = (1.8 + (angle(seconds, 1.3) + i as f32).sin()) * scale;
        let color = [light[0], light[1], light[2], 174];
        emit(Line([[x - r, y], [x + r, y]], scale, color));
        emit(Line([[x, y - r * 1.6], [x, y + r * 1.6]], scale, color));
    }

    if festive {
        let x = width * TREE.0;
        let h = TREE.1 * scale;
        for (level, (_, r, bottom)) in branches(height - 44. * scale, h).enumerate() {
            for j in 0..level + 2 {
                let dx = (j as f32 / (level + 1) as f32 - 0.5) * 1.34;
                let pos = [x + dx * r, bottom - (0.12 + dx * dx * 0.14) * h];
                let mut bulb = if (level + j) % 3 == 0 {
                    [255, 87, 86, 255]
                } else {
                    light
                };
                emit(Circle(pos, 2.8 * scale, bulb));
                bulb[3] = (90. + 55. * (angle(seconds, 2.) + (level + j) as f32).sin()) as u8;
                emit(Glow(pos, 12. * scale, bulb));
            }
        }
        reindeer(width, height - 16. * scale, scale, seconds, &mut emit);
    }
    snowfall(width, height, scale, scene, &mut emit);
}

fn snowfall(w: f32, h: f32, s: f32, scene: Scene, emit: &mut impl FnMut(Shape)) {
    let time = scene.seconds;
    let working = scene.working;
    let count = (w * h / (3400. * s * s)).clamp(64., 230.) as u32;
    let count = if working {
        motion_count(w, h, count * 2 / 5)
    } else {
        count
    };
    for i in 1..=count {
        let depth = sample(i + 211);
        let angle = angle(time, 0.43 + depth * 0.22) + i as f32;
        let x = sample(i) * w + (angle.sin() * 17. + (angle * 0.57).sin() * 9.) * s;
        let y = (sample(i + 531) * (h + 24.) + travel(time, (12. + depth * 34.) * s, h + 24.))
            .rem_euclid(h + 24.)
            - 12.;
        let [x, y] = breeze([x, y], scene.pointer, s, depth);
        let color = [232, 248, 255, (78. + 166. * depth) as u8];
        if i % 14 != 0 {
            emit(Circle([x, y], (0.75 + depth * 1.65) * s, color));
            continue;
        }
        let r = (5. + depth * 4.) * s;
        for k in 0..6 {
            let (dy, dx) = (angle * 0.6 + k as f32 * TAU / 6.).sin_cos();
            let pt = |a: f32, b: f32| [x + r * (dx * a - dy * b), y + r * (dy * a + dx * b)];
            emit(Line([[x, y], pt(1., 0.)], 1.2 * s, color));
            for side in [-0.23, 0.23] {
                emit(Line([pt(0.49, 0.), pt(0.74, side)], s, color));
            }
        }
    }
}

fn reindeer(width: f32, ground: f32, s: f32, time: f64, emit: &mut impl FnMut(Shape)) {
    // Start in view, wrap only after the trailing hoof leaves the pane.
    let x = (width * 0.18 + travel(time, 46. * s, width + 108. * s)).rem_euclid(width + 108. * s)
        - 54. * s;
    let gait = angle(time, TAU * 1.12);
    let bob = (gait * 2.).cos() * 1.25;
    let p = |dx: f32, dy: f32| [x + dx * s, ground + (dy + bob) * s];
    let fur = [195, 114, 64, 255];
    let dark = [101, 56, 43, 255];
    let cream = [255, 227, 180, 255];
    let red = [236, 49, 61, 255];
    emit(Line(
        [
            [x - 33. * s, ground + 2. * s],
            [x + 33. * s, ground + 2. * s],
        ],
        5. * s,
        [28, 65, 93, 74],
    ));
    // Offset each pair of legs. Lift only the hoof that swings forward.
    for (hip, offset) in [(-13., PI), (14., 0.35), (-13., 0.), (14., PI + 0.35)] {
        let stride = gait + offset;
        let foot = hip + stride.sin() * 8.2;
        let lift = 5. * stride.cos().max(0.);
        let knee = p(
            hip + (foot - hip) * 0.45 + if hip > 0. { 2. } else { -3. },
            -11. - lift * 0.45,
        );
        let ankle = p(foot, -3. - lift - bob);
        emit(Line([p(hip, -22.), knee], 5.5 * s, dark));
        emit(Line([knee, ankle], 3.8 * s, dark));
        emit(Line(
            [ankle, p(foot + 2., -2. - lift - bob)],
            4. * s,
            [44, 31, 36, 255],
        ));
    }
    emit(Line(
        [p(-20., -28.), p(-28., -33. + gait.sin() * 2.)],
        6. * s,
        cream,
    ));
    emit(Line([p(-12., -26.), p(11., -26.)], 23. * s, fur));
    emit(Line([p(10., -24.), p(22., -43.)], 15. * s, fur));
    emit(Line([p(16., -23.), p(22., -35.)], 7. * s, cream));
    for dx in [-15., -7., 1.] {
        emit(Circle(p(dx, -30. + (dx + 7.).abs() * 0.3), 1.8 * s, cream));
    }
    // Scarf, bell, branching antlers, ear, head and glowing nose.
    emit(Line(
        [p(15., -38.), p(-3., -42. + gait.sin() * 2.)],
        5. * s,
        red,
    ));
    emit(Line([p(12., -41.), p(25., -34.)], 6. * s, red));
    emit(Circle(p(24., -30.), 3. * s, [255, 203, 72, 255]));
    for (base, sign) in [(20., -1.), (27., 1.)] {
        let tip = base + 8. * sign;
        emit(Line([p(base, -51.), p(tip, -62.)], 3. * s, cream));
        emit(Line([p(tip, -62.), p(tip, -69.)], 3. * s, cream));
        emit(Line(
            [p(tip, -62.), p(tip + 6. * sign, -65.)],
            3. * s,
            cream,
        ));
        emit(Line(
            [p(base + 4. * sign, -56.5), p(base + 3. * sign, -63.)],
            2.5 * s,
            cream,
        ));
    }
    emit(Line([p(19., -50.), p(10., -55.)], 6. * s, fur));
    emit(Circle(p(25., -48.), 11.5 * s, fur));
    emit(Line([p(29., -44.), p(37., -44.)], 11. * s, cream));
    emit(Circle(p(29., -51.), 2.35 * s, [33, 24, 31, 255]));
    emit(Circle(p(29.5, -52.), 0.8 * s, [255; 4]));
    emit(Glow(p(41., -46.), 14. * s, [255, 65, 68, 160]));
    emit(Circle(p(41., -46.), 4.5 * s, red));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wallpaper_queries_keep_exact_names_aliases_and_controls_unambiguous() {
        for theme in WelcomeTheme::ALL {
            assert!(theme.command_label().contains(theme.chinese_name()));
            assert!(theme.command_label().contains(theme.label()));
            assert_eq!(
                WelcomeTheme::palette_query(theme.command_id()),
                Some(theme.as_str())
            );
            assert_eq!(WelcomeTheme::from_name(theme.label()), Some(theme));
            for name in theme.command_aliases() {
                assert_eq!(WelcomeTheme::from_name(name), Some(theme));
                let query = format!("壁纸： {name}");
                let needle = WelcomeTheme::palette_query(&query).unwrap();
                let hits: Vec<_> = WelcomeTheme::ALL
                    .into_iter()
                    .filter(|t| t.matches_query(needle))
                    .collect();
                assert_eq!(hits, [theme]);
            }
        }
        assert_eq!(WelcomeTheme::palette_query(" wallpaper:  "), Some(""));
        assert_eq!(WelcomeTheme::palette_query("壁纸："), Some(""));
        assert_eq!(WelcomeTheme::palette_query("AuRoRa"), Some("AuRoRa"));
        assert_eq!(WelcomeTheme::palette_query("au"), None);
        assert_eq!(WelcomeTheme::palette_query("theme:aurora"), None);
        let needle = WelcomeTheme::palette_query("WALLPAPER:AuR").unwrap();
        assert_eq!(
            WelcomeTheme::ALL
                .into_iter()
                .filter(|t| t.matches_query(needle))
                .count(),
            2
        );
        let invalid = WelcomeTheme::palette_query("wallpaper:no-such-scene").unwrap();
        assert!(!WelcomeTheme::ALL
            .into_iter()
            .any(|t| t.matches_query(invalid)));
        assert_eq!(WelcomeTheme::from_name(invalid), None);
        for cmd in ["motion", "next", "previous", "toggle", "show", "hide"] {
            assert!(WelcomeTheme::palette_query(&format!("wallpaper:{cmd}")).is_none());
        }
        for (show, hide) in [
            ("显示壁纸", "隐藏壁纸"),
            ("Show wallpaper", "HIDE wallpaper"),
            ("wallpaper:show", "Wallpaper:hide"),
        ] {
            assert_eq!(WelcomeTheme::visibility_query(show), Some(true));
            assert_eq!(WelcomeTheme::visibility_query(hide), Some(false));
        }
        assert_eq!(WelcomeTheme::visibility_query("wallpaper:toggle"), None);
    }

    #[test]
    fn cycling_wraps_and_matches_the_gallery() {
        let n = WelcomeTheme::ALL.len();
        for (i, theme) in WelcomeTheme::ALL.into_iter().enumerate() {
            assert_eq!(theme.offset(1), WelcomeTheme::ALL[(i + 1) % n]);
            assert_eq!(theme.offset(-1), WelcomeTheme::ALL[(i + n - 1) % n]);
            assert_eq!(theme.offset(-(n as isize)), theme);
            assert_eq!(
                theme.offset(isize::MIN).offset(isize::MAX),
                theme.offset(-1)
            );
        }
    }

    #[test]
    fn split_panes_scale_motion_independently_of_the_cached_background() {
        for theme in WelcomeTheme::ALL {
            let mut scene = Scene::new(theme, 2.5, true, None);
            scene.minute = 1190;
            let count = |w, h| {
                let mut n = 0;
                scene.foreground(w, h, |_| n += 1);
                n
            };
            let small = count(360., 240.);
            let large = count(1280., 720.);
            assert!(small > 0 && small < large, "{theme:?} {small}/{large}");
        }
    }

    #[test]
    fn aura_has_a_smooth_pulse_and_keeps_the_glow_outside_the_center() {
        assert!(breath(0.).abs() < 0.001);
        assert!((breath(3.2) - 1.).abs() < 0.001);
        assert!((breath(0.85) - breath(7.25)).abs() < 0.001);
        let frame = |time| {
            let mut shapes = Vec::new();
            draw_aura(1080., 640., time, false, None, |shape| shapes.push(shape));
            shapes
        };
        let still = frame(0.85);
        assert_eq!(still, frame(0.85));
        assert_ne!(still, frame(3.2));
        assert!(still.len() < 450);
        let glows = still.iter().filter(|shape| {
            matches!(shape,
                Glow([x,_],r,_) if *r > 150. && (*x-540.).abs()+*r > 350.
            )
        });
        assert_eq!(glows.count(), 4);
        draw_aura(0., 0., 0., false, None, |_| panic!("empty viewport"));
    }

    #[test]
    fn scenes_are_deterministic_bounded_and_animate() {
        assert_eq!(WelcomeTheme::from_id("unknown"), WelcomeTheme::Winter);
        for theme in WelcomeTheme::ALL {
            assert_eq!(WelcomeTheme::from_id(theme.as_str()), theme);
            let scene = Scene::new(theme, 0.85, true, None);
            let frame = |s: Scene| {
                let mut output = Vec::new();
                s.draw(1280., 720., |shape| output.push(shape));
                output
            };
            let still = frame(scene);
            assert_eq!(still, frame(scene));
            assert!(
                still.len() < 2400,
                "{theme:?} generated {} shapes",
                still.len()
            );
            assert_ne!(
                still,
                frame(Scene {
                    seconds: 1.25,
                    ..scene
                })
            );
            let mut cached = Vec::new();
            scene.background(1280., 720., |s| cached.push(s));
            scene.foreground(1280., 720., |s| cached.push(s));
            assert_eq!(still, cached);
            scene.draw(0., 0., |_| panic!("empty pane"));
            if matches!(theme, WelcomeTheme::Winter | WelcomeTheme::Christmas) {
                assert!(
                    still.len()
                        < frame(Scene {
                            working: false,
                            ..scene
                        })
                        .len()
                );
            }
        }
    }

    #[test]
    fn new_wallpapers_bound_animation_work_in_splits_and_at_4k() {
        for theme in [
            WelcomeTheme::Dunes,
            WelcomeTheme::Fireflies,
            WelcomeTheme::Orbit,
        ] {
            for (w, h) in [
                (1., 1.),
                (96., 55.),
                (240., 900.),
                (1280., 720.),
                (3840., 2160.),
            ] {
                let frame = |working| {
                    let scene = Scene::new(theme, 3.75, working, Some([w * 0.7, h * 0.4]));
                    let mut count = 0;
                    scene.foreground(w, h, |shape| {
                        count += 1;
                        let finite = |p: Point| p.into_iter().all(f32::is_finite);
                        match shape {
                            Circle(p, r, _) | Glow(p, r, _) => {
                                assert!(finite(p) && r.is_finite() && r > 0.)
                            }
                            Line(points, width, _) => assert!(
                                points.into_iter().all(finite) && width.is_finite() && width > 0.
                            ),
                            Quad(points, _) => assert!(points.into_iter().all(finite)),
                            Triangle(points, _) => assert!(points.into_iter().all(finite)),
                        }
                    });
                    count
                };
                let (work, welcome) = (frame(true), frame(false));
                assert!(
                    work > 0 && work < welcome && work <= 48 && welcome <= 120,
                    "{theme:?} {w}×{h}: {work} / {welcome}"
                );
            }
        }
    }

    #[test]
    fn daylight_reflects_local_time_and_backdrops_are_cacheable() {
        let background = |scene: Scene| {
            let mut shapes = Vec::new();
            scene.background(960., 600., |s| shapes.push(s));
            shapes
        };
        let base = Scene::new(WelcomeTheme::Daylight, 0., false, None);
        assert!(base.minute < 1440);
        let hours = [0, 7, 12, 18].map(|h| {
            background(Scene {
                minute: h * 60,
                ..base
            })
        });
        for (i, frame) in hours.iter().enumerate() {
            assert!(!hours[..i].contains(frame));
        }
        for theme in WelcomeTheme::ALL {
            let scene = Scene { theme, ..base };
            assert_eq!(
                background(scene),
                background(Scene {
                    seconds: 3600.,
                    pointer: Some([24., 35.]),
                    working: true,
                    ..scene
                })
            );
        }
    }

    #[test]
    fn pointer_responds_locally_and_releases_without_simulation_state() {
        assert_eq!(breeze([200., 0.], Some([0., 0.]), 1., 1.), [200., 0.]);
        assert!(breeze([42., 0.], Some([0., 0.]), 1., 1.)[0] > 42.);
        for theme in WelcomeTheme::ALL {
            let scene = Scene::new(theme, 2.5, false, None);
            let frame = |pointer| {
                let mut shapes = Vec::new();
                Scene { pointer, ..scene }.foreground(600., 360., |s| shapes.push(s));
                shapes
            };
            let base = frame(None);
            assert!(
                [[105., 80.], [335., 245.], [45., 290.]]
                    .iter()
                    .any(|p| frame(Some(*p)) != base),
                "{theme:?}"
            );
            assert_eq!(frame(None), base);
        }
    }

    #[test]
    fn motion_retains_sub_frame_precision_after_weeks() {
        let uptime = 28. * 86400.;
        let frame = |theme, seconds| {
            let mut out = Vec::new();
            Scene::new(theme, seconds, true, None).foreground(720., 420., |s| out.push(s));
            out
        };
        for theme in WelcomeTheme::ALL {
            assert_ne!(
                frame(theme, uptime),
                frame(theme, uptime + 1. / 60.),
                "{theme:?}"
            );
        }
        assert!((travel(uptime + 0.01, 400., 800.) - 4.).abs() < 0.001);
    }
}
