//! Shared between Anvil, Forge, Ember and Frost. The host owns clipping, time
//! and the original Aura. No textures, font coverage or particle state needed.
use std::f32::consts::{PI, TAU};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WelcomeTheme {
    Aura,
    #[default]
    Winter,
    Christmas,
}

impl WelcomeTheme {
    pub const ALL: [Self; 3] = [Self::Aura, Self::Winter, Self::Christmas];

    pub fn label(self) -> &'static str {
        match self {
            Self::Aura => "Aura",
            Self::Winter => "Winter",
            Self::Christmas => "Christmas",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Aura => "aura",
            Self::Winter => "winter",
            Self::Christmas => "christmas",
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
    Line([Point; 2], f32, Color),
}
use Shape::*;

// A stable distribution keeps the same flakes when a window is resized.
fn sample(index: u32) -> f32 {
    let x = index.wrapping_mul(0x9e3779b9);
    let hash = (x ^ (x >> 16)).wrapping_mul(0x85ebca6b);
    (hash >> 8) as f32 / 16_777_216.0
}

pub fn draw(
    theme: WelcomeTheme,
    width: f32,
    height: f32,
    seconds: f32,
    mut emit: impl FnMut(Shape),
) {
    draw_background(theme, width, height, &mut emit);
    draw_foreground(theme, width, height, seconds, emit);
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
pub fn draw_background(theme: WelcomeTheme, width: f32, height: f32, mut emit: impl FnMut(Shape)) {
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

pub fn draw_foreground(
    theme: WelcomeTheme,
    width: f32,
    height: f32,
    seconds: f32,
    mut emit: impl FnMut(Shape),
) {
    if theme == WelcomeTheme::Aura || width < 1.0 || height < 1.0 {
        return;
    }
    let scale = scene_scale(width, height);
    let festive = theme == WelcomeTheme::Christmas;
    let light = if festive { GOLD } else { ICE };
    for i in 1..34 {
        let x = sample(i) * width;
        let y = sample(i + 61) * height * 0.38;
        let r = (1.8 + (seconds * 1.3 + i as f32).sin()) * scale;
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
                bulb[3] = (90. + 55. * (seconds * 2. + (level + j) as f32).sin()) as u8;
                emit(Glow(pos, 12. * scale, bulb));
            }
        }
        reindeer(width, height - 16. * scale, scale, seconds, &mut emit);
    }
    snowfall(width, height, scale, seconds, &mut emit);
}

fn snowfall(w: f32, h: f32, s: f32, time: f32, emit: &mut impl FnMut(Shape)) {
    let count = (w * h / (3400. * s * s)).clamp(64., 230.) as u32;
    for i in 1..=count {
        let depth = sample(i + 211);
        let angle = time * (0.43 + depth * 0.22) + i as f32;
        let x = sample(i) * w + (angle.sin() * 17. + (angle * 0.57).sin() * 9.) * s;
        let y = (sample(i + 531) * (h + 24.) + time * (12. + depth * 34.) * s).rem_euclid(h + 24.)
            - 12.;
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

fn reindeer(width: f32, ground: f32, s: f32, time: f32, emit: &mut impl FnMut(Shape)) {
    // Start in view, wrap only after the trailing hoof leaves the pane.
    let x = (width * 0.18 + time * 46. * s).rem_euclid(width + 108. * s) - 54. * s;
    let gait = time * TAU * 1.12;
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
    fn scenes_are_deterministic_bounded_and_animate() {
        let frame = |theme, t| {
            let mut shapes = Vec::new();
            draw(theme, 3840., 2160., t, |shape| shapes.push(shape));
            shapes
        };
        assert!(frame(WelcomeTheme::Aura, 0.).is_empty());
        assert_eq!(WelcomeTheme::from_id("unknown"), WelcomeTheme::Winter);
        for theme in [WelcomeTheme::Winter, WelcomeTheme::Christmas] {
            let still = frame(theme, 0.);
            assert!(!still.is_empty() && still.len() < 1000);
            assert_eq!(still, frame(theme, 0.));
            assert_ne!(still, frame(theme, 0.25));
        }
        assert_ne!(
            frame(WelcomeTheme::Winter, 0.),
            frame(WelcomeTheme::Christmas, 0.)
        );
    }
}
