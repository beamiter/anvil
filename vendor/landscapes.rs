//! Backdrops are independent of animation time. The foreground samples
//! absolute time rather than stepping a simulation at the display frame rate.
use super::*;

fn alpha(mut c: Color, a: f32) -> Color {
    c[3] = a.round() as u8;
    c
}
fn mix(a: Color, b: Color, t: f32) -> Color {
    std::array::from_fn(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t).round() as u8)
}
fn band(x: f32, y: f32, right: f32, bottom: f32, top: Color, base: Color) -> Shape {
    Quad(
        [[x, y], [right, y], [right, bottom], [x, bottom]],
        [top, base],
    )
}

const TEAL: Color = [95, 255, 224, 255];
const PINK: Color = [255, 169, 220, 255];

#[derive(Clone, Copy)]
struct SkyLight {
    center: Point,
    radius: f32,
    color: Color,
}

// Opposite arcs fade through the horizon instead of wrapping a single
// light across the entire lake at 06:00 and 18:00. The pair also shares
// one brightness budget as the two reflections trade places.
fn sky_lights(hour: f32, w: f32, h: f32) -> [SkyLight; 2] {
    let (east, up) = ((hour - 12.) * PI / 12.).sin_cos();
    let f = (0.5 + up * 3.).clamp(0., 1.);
    let daylight = f * f * (3. - 2. * f);
    let span = h.min(w * 0.85);
    let body = |side: f32, size: f32, color, strength| SkyLight {
        center: [w * (0.5 + side * east * 0.36), h * (0.55 - side * up * 0.4)],
        radius: span * size,
        color: alpha(color, 255. * strength),
    };
    [
        body(1., 0.057, [255, 243, 195, 255], daylight),
        body(-1., 0.042, ICE, 1. - daylight),
    ]
}

struct View<'a> {
    scene: Scene,
    w: f32,
    h: f32,
    s: f32,
    emit: &'a mut dyn FnMut(Shape),
}
impl View<'_> {
    fn particles(&self, workspace: u32, welcome: u32) -> u32 {
        if self.scene.working {
            motion_count(self.w, self.h, workspace)
        } else {
            welcome
        }
    }

    fn sky(&mut self, zenith: Color, horizon: Color, water: Color, shore: f32) {
        let (w, h) = (self.w, self.h);
        (self.emit)(band(-1., -1., w + 1., shore * h + 1., zenith, horizon));
        (self.emit)(band(
            -1.,
            shore * h,
            w + 1.,
            h + 1.,
            mix(horizon, water, 0.44),
            water,
        ));
    }

    fn stars(&mut self, strength: f32, limit: f32) {
        if strength <= 0. {
            return;
        }
        for i in 0..120 {
            let p = [sample(81 + i) * self.w, sample(441 + i) * limit * self.h];
            let r = 0.35 + sample(i + 222) * 0.98;
            (self.emit)(Circle(
                p,
                self.s * r,
                alpha(ICE, (50. + r * 115.) * strength),
            ));
        }
    }

    /// Overlap neighboring facets by half a pixel to avoid seams under antialiasing.
    fn ridge(&mut self, y: f32, amp: f32, bottom: f32, tint: Color, seed: u32) {
        let segments = 48;
        let height = |i: u32| {
            let x = i as f32 / segments as f32;
            let z = x * TAU + seed as f32;
            (y - amp
                * (0.52 * (z * 2.).cos() + 0.22 * (z * 5.3).sin() + 0.48 * sample(i + seed * 19)))
                * self.h
        };
        for i in 0..segments {
            let dx = self.w / segments as f32;
            let x = i as f32 * dx;
            let b = bottom * self.h;
            (self.emit)(Quad(
                [
                    [x - 0.5, height(i)],
                    [x + dx + 0.5, height(i + 1)],
                    [x + dx + 0.5, b],
                    [x - 0.5, b],
                ],
                [tint, tint],
            ));
        }
    }

    fn ripples(&mut self, waterline: f32, color: Color) {
        let t = self.scene.seconds;
        for i in 0..self.particles(24, 52) {
            let z = sample(i + 41);
            let p = [
                self.w * sample(i + 276) + 9. * self.s * (angle(t, 0.35) + i as f32).sin(),
                self.h * (waterline + z * (1. - waterline)),
            ];
            let [x, y] = breeze(p, self.scene.pointer, self.s, 0.18);
            let length = self.s * (2. + 24. * z) * sample(i + 52);
            let a = (angle(t, 1.4) + i as f32).sin() * 28. + 46.;
            (self.emit)(Line(
                [[x - length, y], [x + length, y]],
                (0.75 + z) * self.s,
                alpha(color, a),
            ));
        }
    }

    fn city(&mut self) {
        let (w, h, s) = (self.w, self.h, self.s);
        self.sky(
            [12, 13, 43, 255],
            [109, 92, 169, 255],
            [9, 16, 50, 255],
            0.79,
        );
        for (x, light) in [(0.17, TEAL), (0.76, PINK)] {
            (self.emit)(Glow([w * x, h * 0.56], h * 0.66, alpha(light, 106.)));
        }
        for row in 0..2 {
            let n = if row == 0 { 42 } else { 27 };
            let dx = w / n as f32;
            for i in 0..n {
                let seed = i + 386 + row * 93;
                let x = dx * i as f32;
                let top = h * (0.67 - 0.34 * sample(seed) + 0.09 * row as f32);
                let shade = if row == 0 {
                    [42, 52, 101, 255]
                } else {
                    [16, 24, 57, 255]
                };
                let lamp = match seed % 5 {
                    0 => PINK,
                    1 => GOLD,
                    _ => TEAL,
                };
                (self.emit)(band(
                    x - 0.5,
                    top,
                    x + dx + 0.5,
                    h * 0.79,
                    shade,
                    [11, 19, 49, 255],
                ));
                if seed % 4 == 0 {
                    let tip = [x + dx * 0.5, top - h * 0.062];
                    (self.emit)(Line([tip, [tip[0], top]], 1.5 * s, shade));
                    (self.emit)(Circle(tip, 1.45 * s, lamp));
                    (self.emit)(Glow(tip, s * 10., lamp));
                }
                for j in 0..if row == 0 { 3 } else { 8 } {
                    let k = j + seed * 13;
                    let p = [
                        x + dx * (0.13 + 0.22 * (k % 4) as f32),
                        top + (h * 0.77 - top) * (0.12 + sample(k) * 0.86),
                    ];
                    (self.emit)(Line(
                        [p, [p[0] + dx * 0.095, p[1]]],
                        1.8 * s,
                        alpha(lamp, 56. + sample(k + 161) * 154.),
                    ));
                }
                if row == 1 && seed % 3 != 0 {
                    let y = top + h * 0.01;
                    (self.emit)(Line(
                        [[x + dx * 0.13, y], [x + dx * 0.13, y + 0.09 * h]],
                        2. * s,
                        lamp,
                    ));
                    (self.emit)(Glow([x, y], 29. * s, alpha(lamp, 110.)));
                    (self.emit)(band(
                        x,
                        h * 0.79,
                        x + dx * 0.47,
                        h,
                        alpha(lamp, 95.),
                        alpha(lamp, 0.),
                    ));
                }
            }
        }
        // Out-of-focus streetlights reflected in the wet glass.
        for i in 0..36 {
            let p = [sample(i + 40) * w, h * (0.64 + 0.16 * sample(i + 298))];
            let r = (3. + sample(i + 999) * 13.) * s;
            let c = [TEAL, GOLD, PINK][i as usize % 3];
            (self.emit)(Glow(p, 2.6 * r, alpha(c, 130.)));
            (self.emit)(Circle(p, r, alpha(c, 78.)));
        }
    }

    fn rain(&mut self) {
        self.ripples(0.8, [165, 204, 255, 255]);
        let (w, h, s, t) = (self.w, self.h, self.s, self.scene.seconds);
        for i in 0..self.particles(70, 153) {
            let depth = sample(i + 526);
            let drop = i % 4 == 0;
            let speed = if drop {
                9. + 34. * depth
            } else {
                190. + 280. * depth
            };
            let y = (sample(i + 291) * (h + 70.) + travel(t, speed * s, h + 70.))
                .rem_euclid(h + 70.)
                - 35.;
            let x = sample(i + 444) * w + (h * 0.5 - y) * if drop { 0.012 } else { 0.124 };
            let [x, y] = breeze([x, y], self.scene.pointer, s, depth);
            if drop {
                let r = (1.45 + depth * 3.2) * s;
                (self.emit)(Line(
                    [[x, y - r * 4.], [x, y]],
                    0.7 * r,
                    [191, 216, 255, 48],
                ));
                (self.emit)(Circle([x, y], r, [5, 17, 54, 167]));
                (self.emit)(Circle(
                    [x - r * 0.31, y - r * 0.34],
                    r * 0.28,
                    [209, 238, 255, 222],
                ));
                (self.emit)(Line(
                    [[x - r * 0.34, y + r * 0.62], [x + r * 0.34, y + r * 0.5]],
                    s,
                    [154, 203, 252, 169],
                ));
            } else {
                let l = (7. + depth * 28.) * s;
                (self.emit)(Line(
                    [[x, y], [x + l * 0.124, y - l]],
                    (0.65 + depth * 0.62) * s,
                    alpha(ICE, 31. + depth * 74.),
                ));
            }
        }
    }

    fn polar_night(&mut self) {
        let (w, h) = (self.w, self.h);
        self.sky(
            [4, 12, 41, 255],
            [33, 113, 136, 255],
            [4, 15, 39, 255],
            0.78,
        );
        self.stars(0.92, 0.62);
        (self.emit)(Glow([w * 0.32, h * 0.35], h * 0.62, [50, 255, 185, 80]));
        (self.emit)(Glow([w * 0.94, h * 0.38], h * 0.61, [142, 112, 254, 140]));
        self.ridge(0.62, 0.125, 0.78, [44, 90, 125, 255], 31);
        self.ridge(0.69, 0.09, 0.78, [13, 39, 74, 255], 98);
        self.ridge(0.743, 0.041, 0.78, [5, 22, 46, 255], 13);
        for i in 0..16 {
            let x = w * (0.78 + sample(910 + i) * 0.15);
            (self.emit)(Circle([x, h * 0.773], self.s, GOLD));
            (self.emit)(Line(
                [[x, h * 0.79], [x, h * (0.794 + sample(i + 387) * 0.024)]],
                self.s,
                alpha(GOLD, 122.),
            ));
        }
    }

    fn aurora(&mut self) {
        let (w, h, t) = (self.w, self.h, self.scene.seconds);
        self.ripples(0.792, TEAL);
        let offset = self.scene.pointer.map_or(0., |[x, _]| (x / w - 0.5) * 1.15);
        // Joined vertical gradient strips form two translucent curtains.
        let n = if self.scene.working {
            (w / 10.).clamp(30., 176.) as u32
        } else {
            (w / 6.).clamp(50., 176.) as u32
        };
        // Taper the tilt at the edges so even portrait panes are covered.
        let tilt = |x: f32| 0.06 * h.min(w) * (x / w * 7.).clamp(0., 1.);
        for layer in 0..2 {
            let phase = angle(t, 0.23) + layer as f32 * 3.1 + offset;
            let hem = |x: f32| {
                let fold = (x * 11. + phase).sin();
                0.23 + 0.08 * layer as f32
                    + 0.085 * (x * 6.5 + phase + fold * 0.6).sin()
                    + 0.021 * (x * 25. - phase * 1.8).cos()
            };
            for i in 0..n {
                let u = i as f32 / n as f32;
                let x = w * u;
                let x2 = x + w / n as f32 + 0.7;
                let (y, y2) = (hem(u) * h, hem(u + 1. / n as f32) * h);
                let shimmer = 0.5 + 0.5 * (u * 17. + phase * 2.).sin();
                let c = mix(
                    [61, 255, 177, 255],
                    [169, 121, 255, 255],
                    (u + 0.22 * shimmer).clamp(0., 1.),
                );
                let d = h * (0.15 + 0.12 * shimmer + 0.08 * sample(812 + i));
                let edge = alpha(
                    c,
                    (90. + shimmer * 106.) * if layer == 0 { 1. } else { 0.58 },
                );
                (self.emit)(Quad(
                    [
                        [x + tilt(x), y - d],
                        [x2 + tilt(x2), y2 - d],
                        [x2, y2],
                        [x, y],
                    ],
                    [alpha(c, 0.), edge],
                ));
                (self.emit)(Quad(
                    [[x, y], [x2, y2], [x2, y2 + d * 0.19], [x, y + d * 0.19]],
                    [edge, alpha(c, 0.)],
                ));
                if layer == 0 {
                    (self.emit)(band(
                        x,
                        h * 0.79,
                        x2,
                        h * 1.02,
                        alpha(c, 26. + 54. * shimmer),
                        alpha(c, 0.),
                    ));
                }
            }
        }
    }

    fn cosmos(&mut self) {
        let (w, h, s) = (self.w, self.h, self.s);
        self.sky(
            [10, 8, 41, 255],
            [116, 73, 161, 255],
            [17, 20, 61, 255],
            0.89,
        );
        for i in 0..9 {
            let x = i as f32 * 0.136;
            let p = [w * x, h * (0.68 - 0.63 * x + 0.035 * (x * 10.).sin())];
            (self.emit)(Glow(
                p,
                0.31 * h,
                if i % 2 == 0 {
                    [94, 136, 253, 112]
                } else {
                    [236, 112, 206, 91]
                },
            ));
        }
        self.stars(1., 0.8);
        for i in 0..225 {
            let u = sample(i + 298);
            let y = 0.68 - 0.63 * u + (sample(i + 654) + sample(i + 747) - 1.) * 0.19;
            (self.emit)(Circle(
                [u * w, y * h],
                s * (0.32 + sample(i + 334) * 0.68),
                alpha(ICE, 55. + 151. * sample(i + 67)),
            ));
        }
        self.ridge(0.78, 0.11, 1., [48, 41, 97, 255], 7);
        self.ridge(0.845, 0.14, 1., [23, 25, 65, 255], 16);
        self.ridge(0.91, 0.13, 1., [9, 14, 41, 255], 13);
    }

    fn meteors(&mut self) {
        let (w, h, s, t) = (self.w, self.h, self.s, self.scene.seconds);
        for i in 0..self.particles(10, 24) {
            let p = [w * sample(i + 263), h * 0.72 * sample(345 + i)];
            let [x, y] = breeze(p, self.scene.pointer, s, 0.45);
            let r = (2.3 + 1.8 * (angle(t, 1.25) + i as f32).sin()) * s;
            for (dx, dy) in [(r, 0.), (0., r * 1.35)] {
                (self.emit)(Line(
                    [[x - dx, y - dy], [x + dx, y + dy]],
                    s,
                    alpha(ICE, 188.),
                ));
            }
        }
        for i in 0..self.particles(4, 7) {
            let cycle = 4. + sample(i + 517) * 3.5;
            let clock = t / f64::from(cycle) + f64::from(i) * 0.29;
            let u = clock.fract() as f32 * 2.;
            if u >= 1. {
                continue;
            }
            let seed = i + (clock.floor() as u32 % 10_000_000) * 83;
            let p = [
                w * (sample(seed + 50) * 0.86 + 0.38 - u * 0.54),
                h * (0.03 + sample(seed + 60) * 0.32 + u * 0.25),
            ];
            let [x, y] = breeze(p, self.scene.pointer, s, 0.12);
            let k = (PI * u).sin();
            let l = s * (96. + 142. * sample(seed + 95)) * k;
            let tail = [x + l, y - l * 0.46 * h / w];
            let c = if i % 3 == 1 { PINK } else { ICE };
            (self.emit)(Quad(
                [
                    [tail[0], tail[1] - 0.3],
                    [tail[0], tail[1] + 0.3],
                    [x, y + 1.4 * s],
                    [x, y - 1.4 * s],
                ],
                [alpha(c, 0.), alpha(c, 255. * k)],
            ));
            (self.emit)(Glow([x, y], s * 17., alpha(c, 162. * k)));
            (self.emit)(Circle([x, y], s * 2.2, alpha(ICE, 255. * k)));
        }
    }

    fn reef(&mut self) {
        let (w, h, s) = (self.w, self.h, self.s);
        (self.emit)(band(0., 0., w, h, [20, 151, 174, 255], [2, 11, 49, 255]));
        (self.emit)(Glow([w * 0.32, 0.], h * 0.7, [92, 255, 227, 115]));
        for i in 0..22 {
            let x = sample(i + 948) * w;
            let d = (0.01 + sample(i + 266) * 0.082) * w;
            let end = x + (x - w * 0.34) * 0.7 - h * 0.12;
            (self.emit)(Quad(
                [
                    [x, 0.],
                    [x + d, 0.],
                    [end + 2. * d, h * 0.87],
                    [end, h * 0.87],
                ],
                [alpha(ICE, 9. + sample(i + 177) * 39.), alpha(TEAL, 0.)],
            ));
        }
        self.ridge(0.8, 0.114, 1., [12, 60, 98, 255], 4);
        self.ridge(0.88, 0.095, 1., [6, 35, 70, 255], 75);
        for i in 0..23 {
            let x = w * sample(i + 328);
            let height = h * (0.06 + 0.225 * sample(i + 673)) * (0.45 + (x / w - 0.5).abs() * 1.35);
            let tint = if i % 4 == 0 {
                [75, 101, 153, 255]
            } else {
                [13, 83, 105, 255]
            };
            let mut p = [x, h * 0.985];
            for j in 0..7 {
                let k = i * 11 + j;
                let tip = [
                    p[0] + (sample(k + 883) - 0.5) * height * 0.21,
                    p[1] - height * 0.14,
                ];
                let side = if j % 2 == 0 { 1. } else { -1. };
                let arm = [
                    p[0] + side * height * (0.07 + sample(k + 548) * 0.127),
                    p[1] - height * 0.115,
                ];
                let r = s * (8. - j as f32 * 0.9);
                (self.emit)(Line([p, tip], r, tint));
                (self.emit)(Line([p, arm], r * 0.57, tint));
                (self.emit)(Line(
                    [
                        arm,
                        [arm[0] + side * height * 0.013, arm[1] - height * 0.09],
                    ],
                    r * 0.54,
                    tint,
                ));
                p = tip;
            }
        }
        self.ridge(0.945, 0.05, 1., [3, 19, 48, 255], 78);
    }

    fn shoals(&mut self) {
        let (w, h, s, t) = (self.w, self.h, self.s, self.scene.seconds);
        for i in 0..self.particles(41, 75) {
            let z = sample(i + 683);
            let p = [
                w * sample(i + 488) + 15. * s * (i as f32 + angle(t, 0.51)).cos(),
                h - (h * sample(i + 183) + travel(t, s * (9. + z * 26.), h)).rem_euclid(h),
            ];
            let [x, y] = breeze(p, self.scene.pointer, s, z);
            let r = s * (0.6 + z * z * 3.);
            (self.emit)(Circle([x, y], r, alpha(TEAL, 52. + z * 68.)));
            (self.emit)(Circle(
                [x - r * 0.28, y - r * 0.4],
                r * 0.31,
                alpha(ICE, 183.),
            ));
        }
        // Sample each school separately so a small split keeps both directions.
        for i in (0..self.particles(14, 14)).chain((0..self.particles(10, 10)).map(|i| i + 14)) {
            let left = i >= 14;
            let span = w * 1.36;
            let trail = sample(i + 183);
            let distance = (span * (if left { 0.44 } else { 0.27 })
                + travel(t, s * if left { 30. } else { 43. }, span)
                - trail * w * 0.28)
                .rem_euclid(span);
            let p = [
                if left { w - distance } else { distance },
                h * (if left { 0.32 } else { 0.58 }
                    + (sample(i + 652) - 0.5) * (0.09 + trail * 0.24))
                    + s * 8. * (angle(t, 1.5) + i as f32).sin(),
            ];
            let [x, y] = breeze(p, self.scene.pointer, s, 0.6);
            let r = (6. + sample(i + 728) * 10.) * s;
            let dx = if left { -r } else { r };
            let tail = x - dx * (1.23 + 0.22 * (angle(t, 5.) + i as f32).sin());
            let c = if left {
                [3, 57, 93, 172]
            } else {
                [84, 205, 201, 197]
            };
            (self.emit)(Quad(
                [
                    [x + dx, y],
                    [x, y + r * 0.37],
                    [x - dx * 0.87, y],
                    [x, y - r * 0.38],
                ],
                [c, c],
            ));
            (self.emit)(Triangle(
                [
                    [x - dx * 0.6, y],
                    [tail, y - r * 0.34],
                    [tail, y + r * 0.34],
                ],
                c,
            ));
        }
    }

    fn blossom(&mut self, [x, y]: Point, r: f32, seed: u32) {
        let c = mix(
            [229, 125, 167, 255],
            [255, 235, 235, 255],
            sample(seed + 993),
        );
        for j in 0..5 {
            let a = j as f32 * TAU / 5. + seed as f32;
            (self.emit)(Circle(
                [x + r * a.cos() * 0.61, y + r * a.sin() * 0.61],
                r * 0.53,
                c,
            ));
        }
        (self.emit)(Circle([x, y], r * 0.255, GOLD));
    }

    fn spring(&mut self) {
        let (w, h, s) = (self.w, self.h, self.s);
        self.sky(
            [90, 68, 131, 255],
            [255, 177, 175, 255],
            [78, 56, 119, 255],
            0.748,
        );
        let sun = [w * 0.817, h * 0.445];
        (self.emit)(Glow(sun, h * 0.43, [255, 182, 132, 212]));
        (self.emit)(Circle(sun, h * 0.081, [255, 235, 191, 255]));
        self.ridge(0.596, 0.086, 0.748, [172, 115, 158, 255], 5);
        self.ridge(0.689, 0.068, 0.748, [104, 74, 125, 255], 4);
        (self.emit)(band(
            0.,
            h * 0.6,
            w,
            h * 0.75,
            alpha(PINK, 0.),
            alpha(PINK, 135.),
        ));
        self.ridge(0.73, 0.042, 0.75, [70, 50, 97, 255], 3);
        for i in 0..47 {
            let y = h * (0.75 + sample(i + 591) * 0.25);
            let x = sun[0] + s * (sample(i + 314) - 0.5) * 81.;
            (self.emit)(Line(
                [[x, y], [x + s * sample(i + 168) * 40., y]],
                s * 1.8,
                alpha(GOLD, 114.),
            ));
        }
        let bark = [55, 29, 67, 255];
        let limb = [
            [-0.02, 0.36],
            [0.054, 0.223],
            [0.136, 0.179],
            [0.18, 0.1],
            [0.293, 0.054],
            [0.372, 0.083],
            [0.459, 0.042],
        ];
        for (i, points) in limb.windows(2).enumerate() {
            let p = [points[0][0] * w, points[0][1] * h];
            let tip = [points[1][0] * w, points[1][1] * h];
            let r = s * (23. - 3.9 * i as f32);
            (self.emit)(Line([p, tip], r, bark));
            for j in 0..3 {
                let k = i as u32 * 3 + j;
                let q = [
                    tip[0] + w * 0.11 * (sample(k + 381) - 0.28),
                    tip[1] + h * 0.27 * (sample(k + 439) - 0.47),
                ];
                (self.emit)(Line([tip, q], s * (2. + sample(k + 626) * 4.), bark));
                for n in 0..7 {
                    let seed = k * 7 + n;
                    let t = sample(seed + 291);
                    let center = [
                        q[0] + (tip[0] - q[0]) * t + s * 58. * (sample(seed + 378) - 0.5),
                        q[1] + (tip[1] - q[1]) * t + s * 54. * (sample(seed + 448) - 0.5),
                    ];
                    self.blossom(center, s * (5. + sample(seed + 555) * 9.), seed);
                }
            }
        }
    }

    fn petals(&mut self) {
        self.ripples(0.76, GOLD);
        let (w, h, s, t) = (self.w, self.h, self.s, self.scene.seconds);
        for i in 0..self.particles(42, 86) {
            let z = sample(i + 863);
            let a = i as f32 + angle(t, 0.65 + z);
            let p = [
                (sample(i + 789) * w + travel(t, s * (20. + z * 25.), w + 20.) + s * a.sin() * 29.)
                    .rem_euclid(w + 20.)
                    - 10.,
                (sample(i + 443) * h + travel(t, s * (20. + z * 36.), h + 20.) + s * a.cos() * 12.)
                    .rem_euclid(h + 20.)
                    - 10.,
            ];
            let [x, y] = breeze(p, self.scene.pointer, s, z);
            let r = s * (2. + z * 5.);
            let (dx, dy) = (a.cos() * r, a.sin() * r);
            let tilt = 0.15 + 0.48 * (a * 1.6).sin().abs();
            let c = mix([255, 154, 200, 202], [255, 240, 238, 251], sample(i + 474));
            (self.emit)(Quad(
                [
                    [x - dx, y - dy],
                    [x + dy * tilt, y - dx * tilt],
                    [x + dx, y + dy],
                    [x - dy * tilt, y + dx * tilt],
                ],
                [c, alpha(PINK, 191.)],
            ));
        }
    }

    fn daylight(&mut self) {
        let (w, h) = (self.w, self.h);
        let hour = f32::from(self.scene.minute) / 60.;
        let (top, horizon, night) = palette(hour);
        self.sky(top, horizon, mix(top, [14, 27, 62, 255], 0.68), 0.76);
        self.stars(night, 0.62);
        let lights = sky_lights(hour, w, h);
        for light in lights {
            if light.color[3] == 0 {
                continue;
            }
            (self.emit)(Glow(
                light.center,
                light.radius * 5.5,
                alpha(light.color, f32::from(light.color[3]) * 0.57),
            ));
            (self.emit)(Circle(light.center, light.radius, light.color));
        }
        for i in 0..3 {
            let z = i as f32;
            let color = mix(horizon, [6, 19, 46, 255], 0.47 + 0.21 * z);
            self.ridge(0.555 + 0.085 * z, 0.12 - 0.038 * z, 0.76, color, 5 + i * 8);
        }
        // The minute-keyed backdrop owns the dense reflection. Only the
        // small set of foreground ripples needs to move each frame.
        for light in lights {
            if light.color[3] == 0 {
                continue;
            }
            for i in 0..44 {
                let depth = sample(i + 338);
                let spread = w.min(h * 1.7) * (0.045 + 0.15 * depth);
                let x = light.center[0] + (sample(i + 432) - 0.5) * spread;
                let y = h * (0.765 + depth * 0.228);
                let half = light.radius * (0.075 + 0.32 * sample(i + 482));
                let brightness = f32::from(light.color[3]) * (0.58 - depth * 0.39);
                (self.emit)(Line(
                    [[x - half, y], [x + half, y]],
                    (1. + depth) * self.s,
                    alpha(light.color, brightness),
                ));
            }
        }
    }

    fn flight(&mut self) {
        let (w, h, s, t) = (self.w, self.h, self.s, self.scene.seconds);
        let (_, _, night) = palette(f32::from(self.scene.minute) / 60.);
        self.ripples(0.768, ICE);
        for i in 0..if night <= 0. {
            0
        } else {
            self.particles(16, 34)
        } {
            let p = [w * sample(81 + i), sample(441 + i) * 0.62 * h];
            let r = s * (1.2 + 0.9 * (angle(t, 1.) + i as f32).sin());
            (self.emit)(Circle(p, r, alpha(ICE, night * 150.)));
        }
        for i in 0..self.particles(10, 10) {
            let z = i as f32;
            let x = (w * 0.24 + travel(t, s * 21., w + 280. * s)).rem_euclid(w + 280. * s)
                - z * 24. * s;
            let y = h * 0.32
                + s * (if i % 2 == 0 { z * 9. } else { -z * 6. }
                    + 13. * (z + angle(t, 0.65)).sin());
            let [x, y] = breeze([x, y], self.scene.pointer, s, 0.85);
            for dir in [-1., 1.] {
                let tip = [
                    x + dir * s * (9. - z * 0.38),
                    y - s * (3. + 3.6 * (angle(t, 3.2) + z).sin()),
                ];
                (self.emit)(Line([[x, y], tip], s * 1.8, [21, 30, 59, 190]));
            }
        }
    }

    fn dunes(&mut self) {
        let (w, h, s) = (self.w, self.h, self.s);
        // Keep the light source above the card, even in a small split.
        let sun = [w * 0.79, h * 0.275];
        let rose = [204, 94, 86, 255];
        (self.emit)(band(
            -1.,
            -1.,
            w + 1.,
            h * 0.34 + 1.,
            [43, 28, 65, 255],
            rose,
        ));
        (self.emit)(band(
            -1.,
            h * 0.34,
            w + 1.,
            h * 0.66,
            rose,
            [255, 189, 112, 255],
        ));
        (self.emit)(Glow(sun, h * 0.55, [255, 160, 88, 154]));
        let r = h.min(w) * 0.078;
        (self.emit)(Glow(sun, r * 1.7, [255, 226, 159, 200]));
        (self.emit)(Circle(sun, r, [255, 236, 183, 255]));
        for i in 0..24 {
            let x = w * sample(i + 827);
            let y = h * (0.18 + 0.28 * sample(i + 451));
            let length = w * (0.012 + 0.117 * sample(i + 714));
            (self.emit)(Triangle(
                [
                    [x - length, y],
                    [x + length, y],
                    [x, y + s * (1. + sample(i) * 3.)],
                ],
                [255, 204, 145, 56],
            ));
        }
        self.ridge(0.513, 0.046, 1., [204, 109, 93, 255], 7);

        // Each crest has a sunlit slope and a cooler slip face. The grading
        // follows the local slope, so it stays aligned at any aspect ratio.
        let layers = [
            ([249, 161, 100, 255], [168, 74, 85, 255]),
            ([242, 132, 76, 255], [132, 56, 81, 255]),
            ([221, 100, 67, 255], [96, 43, 72, 255]),
            ([182, 74, 60, 255], [64, 33, 62, 255]),
            ([126, 54, 61, 255], [38, 25, 50, 255]),
        ];
        let n = (w / 15.).clamp(32., 96.) as u32;
        for (layer, (lit, dark)) in layers.into_iter().enumerate() {
            let z = layer as f32;
            let crest = |u: f32| {
                let wave = u * 6.6 + z * 2.3;
                h * (0.56
                    + 0.097 * z
                    + (0.05 + 0.013 * z) * (wave.sin() + 0.25 * (wave * 2. + 0.5).sin()))
            };
            let light = |u: f32| {
                let wave = u * 6.6 + z * 2.3;
                let slope = (0.05 + 0.013 * z) * 6.6 * (wave.cos() + 0.5 * (wave * 2. + 0.5).cos());
                (0.46 + slope).clamp(0., 1.)
            };
            for i in 0..n {
                let u = i as f32 / n as f32;
                let v = (i + 1) as f32 / n as f32;
                let (y, next) = (crest(u), crest(v));
                let facing = light(u);
                let x = w * u - 0.5;
                let right = w * v + 0.5;
                (self.emit)(Quad(
                    // Match the midpoint heights so Cairo and Iced interpolate
                    // horizontally, without visible bands between adjacent strips.
                    [
                        [x, 2.2 * h - y],
                        [x, y],
                        [right, next],
                        [right, 2.2 * h - next],
                    ],
                    [mix(dark, lit, facing), mix(dark, lit, light(v))],
                ));
                if facing > 0.2 {
                    (self.emit)(Line(
                        [[x, y], [right, next]],
                        s * (0.8 + z * 0.26),
                        alpha(GOLD, 100. * facing),
                    ));
                }
            }
        }
        (self.emit)(band(
            -1.,
            h * 0.54,
            w + 1.,
            h + 1.,
            [36, 15, 43, 0],
            [36, 15, 43, 115],
        ));
    }

    fn sand(&mut self) {
        let (w, h, s, t) = (self.w, self.h, self.s, self.scene.seconds);
        let span = w + 52. * s;
        for i in 0..self.particles(28, 80) {
            let z = sample(i + 75);
            let a = angle(t, 0.38 + 0.23 * z) + i as f32;
            let x = (sample(i + 31) * span + travel(t, s * (18. + 41. * z), span)).rem_euclid(span)
                - 26. * s;
            let y = h * (0.48 + 0.5 * sample(i + 649))
                + s * (a.sin() * 5. + 10. * (x / w * 7. + a).cos());
            let [x, y] = breeze([x, y], self.scene.pointer, s, z);
            let l = (1. + 10. * z.powi(2)) * s;
            (self.emit)(Line(
                [[x - l, y + 0.1 * l], [x, y]],
                s * (0.58 + 0.65 * z),
                alpha(GOLD, (64. + 42. * a.sin()) * z + 16.),
            ));
        }
    }

    fn forest(&mut self) {
        let (w, h, s) = (self.w, self.h, self.s);
        let moon = [w * 0.74, h * 0.18];
        self.sky(
            [5, 24, 41, 255],
            [81, 159, 132, 255],
            [5, 35, 43, 255],
            0.71,
        );
        self.stars(0.42, 0.36);
        (self.emit)(Glow(moon, h * 0.34, [164, 244, 216, 140]));
        (self.emit)(Circle(moon, h.min(w) * 0.041, [220, 253, 219, 255]));
        // Narrow shafts of moonlight break up the solid banks of trees.
        for i in 0..9 {
            let x = moon[0] + (sample(81 + i) - 0.5) * w * 0.5;
            let dx = (x - moon[0]) * 1.25 - 0.19 * w;
            let radius = (0.008 + sample(234 + i) * 0.048) * w;
            (self.emit)(Quad(
                [
                    [x, 0.],
                    [x + radius, 0.],
                    [x + dx + radius * 1.8, h * 0.82],
                    [x + dx, h * 0.82],
                ],
                [[176, 250, 198, 0], [175, 253, 205, 34]],
            ));
        }
        for (layer, tint) in [[29, 91, 87, 255], [13, 63, 65, 255], [5, 38, 46, 255]]
            .into_iter()
            .enumerate()
        {
            let z = layer as f32;
            let base = (0.72 + z * 0.12) * h;
            let count = [38, 22, 12][layer];
            for i in 0..count {
                let seed = i + layer as u32 * 51;
                let u = (i as f32 + sample(seed + 33)) / count as f32;
                let side = (u - 0.5).abs() * 2.;
                if side < z * 0.31 {
                    continue;
                }
                let x = u * w;
                let size =
                    (0.10 + 0.18 * sample(seed + 283) + side.powi(3) * (0.50 + 0.23 * z)) * h;
                let spread = (0.095 * size).min(0.115 * w);
                let tree = mix(tint, [4, 20, 32, 255], 0.27 * sample(seed + 451));
                (self.emit)(Line(
                    [[x, base - size * 0.72], [x, base + h * 0.04]],
                    spread * 0.16,
                    tree,
                ));
                for j in 0..5 {
                    let top = base - size * (1. - j as f32 * 0.138);
                    let left = spread * (0.35 + j as f32 * 0.17);
                    let bottom = top + size * 0.35;
                    (self.emit)(Triangle(
                        [
                            [x - left, bottom],
                            [x, top],
                            [x + left, bottom - size * 0.03],
                        ],
                        tree,
                    ));
                }
            }
            // The distant trees fade into the mist before the next row.
            (self.emit)(band(
                -1.,
                base - h * 0.24,
                w + 1.,
                base + 1.,
                [112, 213, 164, 0],
                [112, 213, 164, 105 - 42 * layer as u8],
            ));
            self.ridge(0.688 + 0.11 * z, 0.042, 1., tint, 11 + layer as u32 * 9);
        }
        for i in 0..96 {
            let x = sample(i + 174) * w;
            let y = (0.92 + 0.08 * sample(247 + i)) * h;
            let size = s * (5. + 42. * sample(i + 134));
            (self.emit)(Triangle(
                [
                    [x - s * 2.8, y + size],
                    [x + size * (sample(i + 773) - 0.5), y - size],
                    [x + s * 2.8, y + size],
                ],
                [8, 46, 49, 219],
            ));
        }
    }

    fn fireflies(&mut self) {
        let (w, h, s, t) = (self.w, self.h, self.s, self.scene.seconds);
        for i in 0..self.particles(22, 58) {
            let z = sample(i + 132);
            let a = angle(t, 0.24 + z * 0.18) + i as f32;
            let p = [
                w * (0.035 + sample(i + 244) * 0.93) + s * (a.sin() * 17. + (a * 2.6).sin() * 6.),
                h * (0.28 + sample(i + 715) * 0.64) + s * (a * 1.41).cos() * 15.,
            ];
            let p = breeze(p, self.scene.pointer, s, z);
            let pulse = 0.17 + 0.83 * (0.5 + 0.5 * (a * 3.2).sin()).powi(2);
            let color = if i % 3 == 0 {
                [170, 255, 113, 255]
            } else {
                [255, 229, 91, 255]
            };
            (self.emit)(Glow(p, s * (8. + 14. * z), alpha(color, 163. * pulse)));
            (self.emit)(Circle(
                p,
                s * (0.86 + 1.24 * z),
                alpha([253, 255, 182, 255], 255. * pulse.sqrt()),
            ));
        }
    }

    fn orbit(&mut self) {
        let (w, h, s) = (self.w, self.h, self.s);
        let planet = Planet::new(w, h);
        (self.emit)(band(
            -1.,
            -1.,
            w + 1.,
            h + 1.,
            [6, 11, 39, 255],
            [58, 49, 103, 255],
        ));
        (self.emit)(Glow(planet.center, h * 0.62, [115, 72, 199, 145]));
        (self.emit)(Glow([w * 0.13, h * 0.72], h * 0.66, [48, 123, 191, 90]));
        self.stars(0.94, 0.9);
        // A small, eclipsed moon balances the brighter planet.
        let moon = [w * 0.16, h * 0.65];
        let r = planet.r * 0.26;
        (self.emit)(Glow(moon, r * 2.4, [140, 204, 253, 97]));
        (self.emit)(Circle(moon, r, ICE));
        (self.emit)(Circle(
            [moon[0] - 0.09 * r, moon[1] + 0.08 * r],
            r,
            [35, 44, 93, 255],
        ));
        planet.rings(PI, self.emit);

        // Draw latitude bands under the front half of the rings. Everything
        // is expressed in the tilted planet's coordinates, including its rim.
        (self.emit)(Circle(
            planet.center,
            planet.r + 1.1 * s,
            [207, 190, 255, 235],
        ));
        (self.emit)(Circle(planet.center, planet.r, [79, 66, 151, 255]));
        for i in 0..64 {
            let y = -1. + i as f32 / 32.;
            let next = (y + 1. / 32. + 0.004).min(1.);
            let left = (1. - y * y).sqrt();
            let right = (1. - next * next).sqrt();
            let f = 0.5 + y * 0.49 + 0.047 * (y * 21.).sin() + 0.017 * (y * 73.).cos();
            let color = mix([237, 184, 243, 255], [39, 30, 94, 255], f.clamp(0., 1.));
            (self.emit)(Quad(
                [
                    planet.point(-left, y),
                    planet.point(left, y),
                    planet.point(right, next),
                    planet.point(-right, next),
                ],
                [color, color],
            ));
        }
        (self.emit)(Glow(
            planet.point(-0.28, -0.51),
            planet.r * 0.76,
            [255, 213, 219, 116],
        ));
        planet.rings(0., self.emit);
        self.ridge(0.86, 0.115, 1., [42, 40, 87, 255], 17);
        self.ridge(0.91, 0.108, 1., [23, 25, 63, 255], 22);
        self.ridge(0.98, 0.083, 1., [11, 19, 46, 255], 4);
    }

    fn satellites(&mut self) {
        let (w, h, s, t) = (self.w, self.h, self.s, self.scene.seconds);
        let planet = Planet::new(w, h);
        for i in 0..self.particles(18, 42) {
            let p = [w * sample(741 + i), h * 0.78 * sample(i + 928)];
            if planet.occludes(p) {
                continue;
            }
            let p = breeze(p, self.scene.pointer, s, 0.65);
            let glow = 0.5 + 0.5 * (angle(t, 0.74) + i as f32).sin();
            (self.emit)(Circle(p, s * (0.6 + glow), alpha(ICE, 54. + glow * 175.)));
        }
        for i in 0..3 {
            let z = i as f32;
            let a = angle(t, 0.12 - z * 0.023) + 1.6 + z * 2.1;
            let position = |theta: f32| {
                planet.point(
                    (2.18 + z * 0.38) * theta.cos(),
                    (0.66 + z * 0.16) * theta.sin(),
                )
            };
            let tint = [ICE, GOLD, PINK][i];
            let mut p = position(a);
            for k in 0..self.particles(5, 12) {
                let b = a - (k + 1) as f32 * 0.024;
                let tail = position(b);
                if b.sin() >= 0. || !planet.occludes(p) {
                    (self.emit)(Line(
                        [p, tail],
                        s * 1.12,
                        alpha(tint, 141. - 12. * k as f32),
                    ));
                }
                p = tail;
            }
            let p = position(a);
            if a.sin() >= 0. || !planet.occludes(p) {
                (self.emit)(Glow(p, s * 14., alpha(tint, 167.)));
                (self.emit)(Circle(p, s * 2.4, tint));
            }
        }
    }
}

struct Planet {
    center: Point,
    r: f32,
}

impl Planet {
    fn new(w: f32, h: f32) -> Self {
        Self {
            center: [w * 0.78, h * 0.29],
            r: (w * 0.156).min(h * 0.176),
        }
    }

    fn point(&self, x: f32, y: f32) -> Point {
        let (sin, cos) = (-0.35_f32).sin_cos();
        [
            self.center[0] + self.r * (x * cos - y * sin),
            self.center[1] + self.r * (x * sin + y * cos),
        ]
    }

    fn occludes(&self, [x, y]: Point) -> bool {
        (x - self.center[0]).powi(2) + (y - self.center[1]).powi(2) < self.r.powi(2)
    }

    fn rings(&self, start: f32, emit: &mut dyn FnMut(Shape)) {
        for (radius, width, color) in [
            (1.54, 0.022, [206, 178, 255, 152]),
            (1.73, 0.082, [196, 158, 239, 186]),
            (1.84, 0.027, [255, 226, 226, 245]),
            (2.01, 0.011, [178, 194, 255, 133]),
        ] {
            let at = |a: f32| self.point(radius * a.cos(), radius * 0.265 * a.sin());
            let mut p = at(start);
            for i in 1..=48 {
                let next = at(start + PI * i as f32 / 48.);
                emit(Line([p, next], self.r * width, color));
                p = next;
            }
        }
    }
}

// Use local civil time, including DST. Interpolating the same night palette
// on both sides of midnight also keeps the scene continuous across dates.
fn palette(hour: f32) -> (Color, Color, f32) {
    let night = ([7, 15, 48, 255], [66, 71, 126, 255], 1.);
    let keys = [
        (0., night),
        (5., night),
        (6.5, ([95, 101, 171, 255], [255, 167, 135, 255], 0.18)),
        (9., ([32, 132, 208, 255], [188, 234, 252, 255], 0.)),
        (14., ([29, 109, 193, 255], [161, 222, 247, 255], 0.)),
        (17., ([86, 102, 177, 255], [255, 190, 131, 255], 0.08)),
        (18.5, ([64, 46, 122, 255], [244, 119, 115, 255], 0.43)),
        (20., night),
        (24., night),
    ];
    for pair in keys.windows(2) {
        let [(a, (x, y, z)), (b, (u, v, l))] = [pair[0], pair[1]];
        if hour <= b {
            let t = (hour - a) / (b - a);
            let t = t * t * (3. - 2. * t);
            return (mix(x, u, t), mix(y, v, t), z + (l - z) * t);
        }
    }
    night
}

pub(super) fn background(scene: Scene, w: f32, h: f32, emit: &mut dyn FnMut(Shape)) {
    let mut view = View {
        scene,
        w,
        h,
        s: scene_scale(w, h),
        emit,
    };
    match scene.theme {
        WelcomeTheme::Rain => view.city(),
        WelcomeTheme::Aurora => view.polar_night(),
        WelcomeTheme::Sakura => view.spring(),
        WelcomeTheme::Ocean => view.reef(),
        WelcomeTheme::Meteors => view.cosmos(),
        WelcomeTheme::Daylight => view.daylight(),
        WelcomeTheme::Dunes => view.dunes(),
        WelcomeTheme::Fireflies => view.forest(),
        WelcomeTheme::Orbit => view.orbit(),
        _ => unreachable!(),
    }
}

pub(super) fn foreground(scene: Scene, w: f32, h: f32, emit: &mut dyn FnMut(Shape)) {
    let mut view = View {
        scene,
        w,
        h,
        s: scene_scale(w, h),
        emit,
    };
    match scene.theme {
        WelcomeTheme::Rain => view.rain(),
        WelcomeTheme::Aurora => view.aurora(),
        WelcomeTheme::Sakura => view.petals(),
        WelcomeTheme::Ocean => view.shoals(),
        WelcomeTheme::Meteors => view.meteors(),
        WelcomeTheme::Daylight => view.flight(),
        WelcomeTheme::Dunes => view.sand(),
        WelcomeTheme::Fireflies => view.fireflies(),
        WelcomeTheme::Orbit => view.satellites(),
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daylight_handover_keeps_both_reflections_local_and_continuous() {
        for (w, h) in [(144., 900.), (1280., 720.), (3840., 600.)] {
            let mut previous = sky_lights(0., w, h);
            for minute in 1..=1440 {
                let now = sky_lights((minute % 1440) as f32 / 60., w, h);
                assert!((254..=256)
                    .contains(&(u16::from(now[0].color[3]) + u16::from(now[1].color[3]))));
                for (a, b) in previous.iter().zip(now) {
                    assert!(a.color[3].abs_diff(b.color[3]) <= 6);
                    assert!((a.center[0] - b.center[0]).abs() < w * 0.002);
                    assert!(b.radius <= b.center[0].min(w - b.center[0]));
                }
                previous = now;
            }
            for hour in [6., 18.] {
                let pair = sky_lights(hour, w, h);
                assert!(pair.iter().all(|s| s.color[3] >= 127));
                assert!((pair[0].center[0] - pair[1].center[0]).abs() > 0.7 * w);
            }
        }
    }
}
