//! What is printed on a part. Models of packages are shared by hundreds of
//! parts, so they carry no name. The text belongs to the part and is put onto
//! the top of its body, turned so that pin 1 is at the lower left.
use crate::{
    Finish, MeshPart, Pose,
    mesh::{DARK, luminance},
};
use bevy::math::{Vec2, Vec3};
use foilfern_core::{
    font::StrokeFont,
    types::{Length, PositiveLength},
};
use std::f32::consts::{PI, TAU};

/// Everything this close to the highest point is on the top face, millimeters.
const TOP: f32 = 0.05;
/// The mark of a laser on epoxy, and the ink on the glaze of a resistor.
const LASER: [f32; 4] = [0.45, 0.46, 0.46, 1.];
const INK: [f32; 4] = [0.86, 0.87, 0.85, 1.];
/// Space between letters and the width of their lines, by their height.
const GAP: f64 = 0.3;
const PEN: f32 = 0.14;
/// Letters and lines of a marking are not larger than this.
const TALLEST: f32 = 1.1;
/// Packages above this size have the text at the upper left and a date code.
const LARGE: f32 = 4.;
/// Heights of the layers of a marking above the body.
const COVER: f32 = 0.002;
const DIMPLE: f32 = 0.004;
const PRINT: f32 = 0.006;

/// Text as strokes of letters which are 1 mm high.
#[derive(Debug, Clone, Default, PartialEq)]
struct Line {
    strokes: Vec<[Vec2; 2]>,
    width: f32,
    /// How far it reaches below the letters.
    below: f32,
}

/// The text on a part, ready to be printed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Marking {
    lines: Vec<Line>,
    date: Line,
}

impl Line {
    /// Text between underscores is underlined.
    fn new(font: &StrokeFont, text: &str) -> Self {
        let inner = text.strip_prefix('_').and_then(|t| t.strip_suffix('_'));
        let underlined = inner.is_some();
        let text = inner.unwrap_or(text);
        let unit = |mm: f64| Length::from_mm(mm).expect("a small constant");
        let fine = |mm: f64| PositiveLength::new(unit(mm)).expect("a positive constant");
        let line = font.stroke_line(text, fine(1.), unit(GAP));
        let paths = line.paths.iter().map(|p| p.flattened_arcs(fine(0.005)));
        let mut strokes: Vec<_> = paths
            .flat_map(|path| {
                let point = |i: usize| {
                    let (x, y) = path.vertices()[i].pos.to_mm();
                    Vec2::new(x as f32, y as f32)
                };
                let ends = 1..path.vertices().len();
                ends.map(|i| [point(i - 1), point(i)]).collect::<Vec<_>>()
            })
            .collect();
        let width = line.width.to_mm() as f32;
        let below = if underlined { 0.3 } else { 0. };
        if underlined {
            strokes.push([Vec2::new(0., -below), Vec2::new(width, -below)]);
        }
        Self {
            strokes,
            width,
            below,
        }
    }
}

impl Marking {
    /// `lines` as in the datasheet, `_512_` for an underlined one. `date` is a
    /// date code; only large packages have the space for it.
    pub fn new<T: AsRef<str>>(font: &StrokeFont, lines: &[T], date: &str) -> Self {
        Self {
            lines: lines.iter().map(|l| Line::new(font, l.as_ref())).collect(),
            date: Line::new(font, date),
        }
    }
}

/// The top of a body in the coordinates of its footprint: middle, half of its
/// size and height above the board.
struct Face {
    middle: Vec2,
    half: Vec2,
    /// The part is longer along Y, with its leads or terminals.
    upright: bool,
    z: f32,
    color: [f32; 4],
    finish: Finish,
    roughness: f32,
}

/// Finds the top face of a body on a board of this thickness.
fn top(body: &[&MeshPart], pose: Pose, board: f32) -> Option<Face> {
    let local = |p: &[f32; 3]| Vec3::from(pose.back(*p, board));
    let points = || body.iter().flat_map(|p| &p.positions).map(local);
    let high = points().reduce(Vec3::max)?;
    let z = high.z;
    let span = high - points().reduce(Vec3::min)?;
    // The largest color up there is the body, others are prints of a supplier
    // and the terminals of a chip.
    body.iter()
        .filter(|part| part.metallic < 1.)
        .filter_map(|part| {
            let mut corners = Vec::new();
            let mut area = 0.;
            for t in part.positions.as_chunks::<3>().0 {
                let t = t.each_ref().map(local);
                if t.iter().all(|p| p.z > z - TOP) {
                    let [a, b, c] = t.map(Vec3::truncate);
                    area += (b - a).perp_dot(c - a).abs();
                    corners.extend([a, b, c]);
                }
            }
            let low = corners.iter().copied().reduce(Vec2::min)?;
            let high = corners.iter().copied().reduce(Vec2::max)?;
            let face = Face {
                middle: (low + high) / 2.,
                half: (high - low) / 2.,
                upright: span.y > span.x,
                z,
                color: part.color,
                finish: part.finish,
                roughness: part.roughness,
            };
            Some((area, face))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, face)| face)
}

/// The quarter turn which brings pin 1 to the lower left of the text.
fn turn(pin: Option<Vec2>, face: &Face) -> f32 {
    let Some(pin) = pin.map(|p| p - face.middle) else {
        return if face.upright { 90. } else { 0. };
    };
    [0_f32, 90., 180., 270.]
        .into_iter()
        .max_by(|a, b| {
            let low = |turn: f32| {
                let p = Vec2::from_angle(-turn.to_radians()).rotate(pin);
                (-p.x).min(-p.y)
            };
            low(*a).total_cmp(&low(*b))
        })
        .unwrap_or(0.)
}

/// One color of a marking, in the coordinates of the text: the origin is in
/// the middle of the face.
struct Sheet {
    part: MeshPart,
    /// From the text to the footprint.
    turn: Vec2,
    middle: Vec2,
    z: f32,
    pose: Pose,
    board: f32,
}

impl Sheet {
    fn triangle(&mut self, points: [Vec2; 3], normals: [Vec3; 3]) {
        let front = (points[1] - points[0]).perp_dot(points[2] - points[0]) >= 0.;
        for i in if front { [0, 1, 2] } else { [0, 2, 1] } {
            let p = self.turn.rotate(points[i]) + self.middle;
            let n = self.turn.rotate(normals[i].truncate()).extend(normals[i].z);
            let p = self.pose.place([p.x, p.y, self.z], self.board);
            self.part.positions.push(p);
            self.part.normals.push(self.pose.turn(n.to_array()));
        }
    }

    fn rectangle(&mut self, half: Vec2) {
        let [a, b, c, d] = [
            -half,
            Vec2::new(half.x, -half.y),
            half,
            Vec2::new(-half.x, half.y),
        ];
        self.triangle([a, b, c], [Vec3::Z; 3]);
        self.triangle([a, c, d], [Vec3::Z; 3]);
    }

    /// A line with round ends.
    fn stroke(&mut self, [a, b]: [Vec2; 2], width: f32) {
        const SIDES: usize = 7;
        let along = (b - a).normalize_or(Vec2::X);
        let side = along.perp() * width / 2.;
        self.triangle([a + side, a - side, b - side], [Vec3::Z; 3]);
        self.triangle([a + side, b - side, b + side], [Vec3::Z; 3]);
        for (center, first) in [(a, side), (b, -side)] {
            let at =
                |i: usize| center + Vec2::from_angle(i as f32 / SIDES as f32 * PI).rotate(first);
            for i in 0..SIDES {
                self.triangle([center, at(i), at(i + 1)], [Vec3::Z; 3]);
            }
        }
    }

    /// The mark of pin 1: flat, but with the normals of a shallow bowl.
    fn bowl(&mut self, middle: Vec2, radius: f32) {
        const SIDES: usize = 40;
        const RINGS: usize = 6;
        let point = |ring: usize, side: usize| {
            let out = Vec2::from_angle(side as f32 / SIDES as f32 * TAU);
            let share = ring as f32 / RINGS as f32;
            // Steep at the edge, even at the bottom.
            let slope = 1.1 * share.powi(4);
            let normal = (-out * slope).extend(1.).normalize();
            (middle + out * radius * share, normal)
        };
        for ring in 0..RINGS {
            for side in 0..SIDES {
                for corners in [[(0, 0), (1, 0), (1, 1)], [(0, 0), (1, 1), (0, 1)]] {
                    let corners = corners.map(|(r, s)| point(ring + r, side + s));
                    self.triangle(corners.map(|c| c.0), corners.map(|c| c.1));
                }
            }
        }
    }

    /// Text whose baseline starts at `at`.
    fn write(&mut self, line: &Line, height: f32, at: Vec2) {
        for stroke in &line.strokes {
            self.stroke(stroke.map(|p| at + p * height), height * PEN);
        }
    }
}

/// The marking of a part whose model is `body`, on a board of this thickness.
/// `pin` is pin 1 in the coordinates of the footprint, for packages which
/// have a mark there. `None` if the body has no top to print on.
pub(crate) fn print(
    marking: &Marking,
    body: &[&MeshPart],
    pose: Pose,
    board: f32,
    pin: Option<Vec2>,
) -> Option<Vec<MeshPart>> {
    let name = &body.first()?.name;
    let face = top(body, pose, board)?;
    let quarter = turn(pin, &face);
    // Size of the face as the reader of the text sees it.
    let size = if quarter % 180. == 0. {
        face.half
    } else {
        Vec2::new(face.half.y, face.half.x)
    } * 2.;
    let large = size.y > LARGE;
    let widest = marking.lines.iter().map(|l| l.width).fold(0.5, f32::max);
    let rows = marking.lines.len().max(1) as f32;
    let below = marking.lines.last().map_or(0., |l| l.below);
    let (wide, high) = match face.finish {
        _ if large => (0.66, 0.4),
        Finish::Molded => (0.62, 0.5),
        // The print on a chip resistor fills it.
        Finish::Even => (0.78, 0.68),
    };
    let height = (size.x * wide / widest)
        .min(size.y * high / (rows * 1.45 - 0.45 + below))
        .min(TALLEST);
    let step = height * 1.45;
    let sheet = |z: f32, part: MeshPart| Sheet {
        part,
        turn: Vec2::from_angle(quarter.to_radians()),
        middle: face.middle,
        z: face.z + z,
        pose,
        board,
    };
    // A clean face covers prints of the supplier and the flat mark of pin 1.
    let mut cover = sheet(
        COVER,
        MeshPart {
            finish: face.finish,
            roughness: face.roughness,
            ..MeshPart::body(name.clone(), face.color)
        },
    );
    cover.rectangle(size / 2.);
    let [r, g, b, a] = face.color;
    let mut dimple = sheet(
        DIMPLE,
        MeshPart {
            finish: Finish::Even,
            roughness: 0.5,
            ..MeshPart::body(name.clone(), [r * 0.62, g * 0.62, b * 0.62, a])
        },
    );
    if pin.is_some() {
        let least = size.min_element();
        let radius = (least * 0.055).clamp(0.09, 0.45);
        let inset = radius + least * if large { 0.09 } else { 0.07 };
        dimple.bowl(-size / 2. + inset, radius);
    }
    // Lasers leave a gray trace in epoxy, everything else is printed. On light
    // bodies the print is dark.
    let color = match face.finish {
        Finish::Molded => LASER,
        _ if luminance(face.color) < DARK => INK,
        _ => [0.12, 0.12, 0.13, 1.],
    };
    let mut print = sheet(
        PRINT,
        MeshPart {
            finish: Finish::Even,
            roughness: 0.9,
            ..MeshPart::body(name.clone(), color)
        },
    );
    for (i, line) in marking.lines.iter().enumerate() {
        // Large packages are filled from the upper left, small ones centered.
        let at = if large {
            Vec2::new(-size.x * 0.36, size.y * 0.4 - height - step * i as f32)
        } else {
            let block = step * (rows - 1.) + height * (1. + below);
            Vec2::new(
                -line.width * height / 2.,
                block / 2. - height - step * i as f32,
            )
        };
        print.write(line, height, at);
    }
    if large {
        let height = height * 0.85;
        let at = Vec2::new(size.x * 0.36 - marking.date.width * height, -size.y * 0.16);
        print.write(&marking.date, height, at);
    }
    let parts = [cover, dimple, print].into_iter().map(|s| s.part);
    Some(parts.filter(|p| !p.positions.is_empty()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The top of a package, seen from above.
    fn body(half: Vec2, color: f32) -> MeshPart {
        let (a, b) = (-half, half);
        let corners = [
            [a.x, a.y],
            [b.x, a.y],
            [b.x, b.y],
            [a.x, a.y],
            [b.x, b.y],
            [a.x, b.y],
        ];
        MeshPart {
            positions: corners.map(|[x, y]| [x, y, 1.4]).to_vec(),
            normals: vec![[0., 0., 1.]; 6],
            ..MeshPart::body("U1".into(), [color, color, color, 1.])
        }
    }

    const HERE: Pose = Pose {
        at: Vec2::ZERO,
        angle: 0.,
        bottom: false,
    };

    /// An A as in NewStroke is enough.
    fn font() -> StrokeFont {
        let font = StrokeFont::new(
            b"[format]\nformat = FontoBene\nformat_version = 1.0\n[font]\nid = a\nletter_spacing = 1.8\nline_spacing = 16\n---\n\n[0041] A\n.86,2.57;5.14,2.57\n0,0;3,9;6,0\n"
                .to_vec(),
        );
        assert!(font.load_error().is_none(), "{:?}", font.load_error());
        font
    }

    #[test]
    fn pin_one_is_at_the_lower_left_of_the_text() {
        let face = Face {
            middle: Vec2::ZERO,
            half: Vec2::splat(3.5),
            upright: false,
            z: 1.4,
            color: LASER,
            finish: Finish::Molded,
            roughness: 0.6,
        };
        for (pin, expected) in [
            // A quad package has it at the left, near the top.
            (Vec2::new(-4.2, 2.8), 270.),
            (Vec2::new(-0.95, -1.3), 0.),
            (Vec2::new(1.3, -0.95), 90.),
            (Vec2::new(0.95, 1.3), 180.),
        ] {
            assert_eq!(turn(Some(pin), &face), expected, "{pin}");
        }
        assert_eq!(turn(None, &face), 0.);
    }

    #[test]
    fn the_print_stays_on_the_body_and_above_it() {
        for (half, lines) in [
            (Vec2::splat(3.5), &["AAAAAA", "AAAAAAA"][..]),
            (Vec2::new(1.45, 0.8), &["AAAA"][..]),
            (Vec2::new(1.45, 0.8), &["A"][..]),
        ] {
            let body = body(half, 0.1);
            let marking = Marking::new(&font(), lines, "AA");
            let parts = print(&marking, &[&body], HERE, 0., Some(Vec2::splat(-1.))).unwrap();
            assert_eq!(parts.len(), 3);
            assert!(parts.iter().all(|p| p.name == "U1"));
            let print = &parts[2];
            assert!(print.positions.len() > 100);
            for [x, y, z] in &print.positions {
                assert!(x.abs() < half.x * 0.9 && y.abs() < half.y * 0.9, "{x} {y}");
                assert!(*z > 1.4);
            }
        }
    }

    #[test]
    fn resistors_have_ink_and_no_mark_of_pin_one() {
        let mut body = body(Vec2::new(0.4, 0.4), 0.1);
        body.finish = Finish::Even;
        let marking = Marking::new(&font(), &["AAA"], "");
        let parts = print(&marking, &[&body], HERE, 0., None).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].finish, Finish::Even);
        assert_eq!(parts[1].color, INK);
        // A line below the letters, both together are in the middle.
        let underlined = Marking::new(&font(), &["_AAA_"], "");
        let line = print(&underlined, &[&body], HERE, 0., None).unwrap();
        assert!(line[1].positions.len() > parts[1].positions.len());
        let ys = line[1].positions.iter().map(|p| p[1]);
        let (low, high) = ys.fold((0_f32, 0_f32), |(a, b), y| (a.min(y), b.max(y)));
        assert!((low + high).abs() < 0.01 && high < 0.4, "{low} {high}");
    }

    #[test]
    fn text_runs_from_terminal_to_terminal() {
        // Between the terminals the body of an 0805 is wider than long.
        let mut middle = body(Vec2::new(0.55, 0.62), 0.1);
        middle.finish = Finish::Even;
        let mut ends = body(Vec2::new(1., 0.62), 0.8);
        ends.metallic = 1.;
        let marking = Marking::new(&font(), &["AAAA"], "");
        let parts = print(&marking, &[&middle, &ends], HERE, 0., None).unwrap();
        let [x, y] = [0, 1].map(|axis| {
            let along = parts[1].positions.iter().map(|p| p[axis]);
            along.fold(0., f32::max)
        });
        assert!(x > y * 1.5, "{x} {y}");
    }

    #[test]
    fn below_the_board_the_print_faces_down() {
        let pose = Pose {
            at: Vec2::new(20., 10.),
            angle: 90.,
            bottom: true,
        };
        let mut body = body(Vec2::new(1.45, 0.8), 0.1);
        let place = |p: &mut [f32; 3]| *p = pose.place(*p, 1.6);
        body.positions.iter_mut().for_each(place);
        let pin = Vec2::new(-1., -1.);
        let marking = Marking::new(&font(), &["AAA"], "");
        let parts = print(&marking, &[&body], pose, 1.6, Some(pin)).unwrap();
        for part in &parts {
            assert!(part.positions.iter().all(|p| p[2] < -1.4));
            assert!(part.normals.iter().all(|n| n[2] < 0.));
        }
        // The dimple is still at pin 1.
        let dimple = Vec3::from(parts[1].positions[0]).truncate();
        let [x, y, _] = pose.place([pin.x, pin.y, 0.], 1.6);
        assert!(dimple.distance(Vec2::new(x, y)) < 0.6, "{dimple}");
    }

    #[test]
    fn a_print_of_the_supplier_does_not_count_as_the_body() {
        let dark = body(Vec2::splat(2.), 0.1);
        let mut logo = body(Vec2::splat(0.5), 0.9);
        logo.positions.iter_mut().for_each(|p| p[2] += 0.02);
        let face = top(&[&logo, &dark], HERE, 0.).unwrap();
        assert_eq!(face.color[0], 0.1);
        assert_eq!(face.half, Vec2::splat(2.));
        assert!((face.z - 1.42).abs() < 1e-5);
    }
}
