//! The script of a film: recorded board states and a list of scenes. A scene
//! is an action with a start and a length. Scenes follow each other unless
//! they say otherwise, so they can also overlap.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::overlay::Line;

/// What is printed on a part.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Marking {
    /// Lines as in the datasheet.
    pub lines: Vec<String>,
    /// Date code, at the lower right of a large package.
    #[serde(default)]
    pub date: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    title: String,
    /// `wide` (16:9), `tall` (9:16) or `square`.
    #[serde(default)]
    format: Format,
    /// Projects by name. Paths are relative to the script.
    states: BTreeMap<String, PathBuf>,
    /// The schematic page as SVG, for the scene `sheet`, or several.
    sheet: Option<Pages>,
    /// 3D models by designator, for parts whose library has none: a STEP file
    /// or `usb-c`. They are placed on the pads of the part.
    #[serde(default)]
    models: BTreeMap<String, PathBuf>,
    /// What is printed on parts, by designator. Without it they have the
    /// marking of the project.
    #[serde(default)]
    markings: BTreeMap<String, Marking>,
    /// Color of what is metal in the 3D model of a part, by designator.
    #[serde(default)]
    metal: BTreeMap<String, String>,
    /// Music and sounds. Without it the film is silent.
    audio: Option<Audio>,
    /// How the agent's log is shown.
    #[serde(default)]
    log: Feed,
    scenes: Vec<Map<String, Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Pages {
    One(PathBuf),
    Many(Vec<PathBuf>),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Feed {
    /// The last entries in a column beside the board.
    #[default]
    Panel,
    /// Only the newest one, as a line at the bottom. Leaves room for titles.
    Line,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Audio {
    /// Beats per minute. Scenes start on half beats.
    pub tempo: f32,
    pub mood: Mood,
    pub sounds: Sounds,
    /// A track to play instead of the generated music.
    pub file: Option<PathBuf>,
    /// Second of that track at which the film starts.
    pub skip: f32,
    /// Levels, 1 is balanced, 0 is off.
    pub music: f32,
    pub effects: f32,
}

impl Default for Audio {
    fn default() -> Self {
        Self {
            tempo: 100.,
            mood: Mood::default(),
            sounds: Sounds::default(),
            file: None,
            skip: 0.,
            music: 1.,
            effects: 1.,
        }
    }
}

impl Audio {
    /// Seconds of a beat.
    pub fn beat(&self) -> f32 {
        60. / self.tempo
    }
}

/// How much of the picture has a sound.
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sounds {
    /// One voice at a time, and soft sounds for what moves the whole picture.
    #[default]
    Few,
    /// Every trace, via, part, number and line. For small boards.
    Many,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mood {
    /// A beat and a bass that come in as the board grows.
    #[default]
    Drive,
    /// Chords and single notes, no drums.
    Calm,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    #[default]
    Wide,
    Tall,
    Square,
}

impl Format {
    /// Width and height for a short side of `n` pixels.
    pub fn size(self, n: u32) -> (u32, u32) {
        let long = (n * 16 / 9).next_multiple_of(2);
        match self {
            Self::Wide => (long, n),
            Self::Tall => (n, long),
            Self::Square => (n, n),
        }
    }
}

/// How new copper appears.
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Style {
    /// A trace stops at a via, the via grows through the board, the trace
    /// goes on along the other side.
    #[default]
    Pierce,
    /// Everything grows at one speed; vias appear as the traces pass.
    Flow,
    /// Copper is there at once with a flash.
    Flash,
}

/// Which connection starts when.
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    /// From left to right, several at a time.
    #[default]
    Left,
    /// From right to left.
    Right,
    /// The shortest first.
    Short,
    /// The longest first.
    Long,
    /// All at once.
    Together,
    /// From left to right, one after the other.
    Single,
}

/// What the camera looks at.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Focus {
    /// Board millimeters.
    pub at: Option<[f32; 2]>,
    #[serde(default)]
    pub parts: Vec<String>,
    #[serde(default)]
    pub nets: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shot {
    /// Turn around the board in degrees, 0 is from the front.
    pub yaw: Option<f32>,
    /// 90 looks straight down, negative values look at the bottom side.
    pub pitch: Option<f32>,
    /// Distance, 1 shows the whole board.
    pub zoom: Option<f32>,
    pub focus: Option<Focus>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    /// State with the new copper.
    pub to: String,
    /// Only these nets change. Default: all.
    #[serde(default)]
    pub nets: Vec<String>,
    /// These nets stay for a later scene.
    #[serde(default)]
    pub skip: Vec<String>,
    #[serde(default)]
    pub style: Style,
    #[serde(default)]
    pub order: Order,
    /// These nets start first, in this order.
    #[serde(default)]
    pub first: Vec<String>,
    /// Seconds a via takes to grow through the board.
    pub via: Option<f32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fly {
    pub to: String,
    pub nets: Vec<String>,
    pub zoom: Option<f32>,
    pub pitch: Option<f32>,
    pub yaw: Option<f32>,
    /// Go below the board where the trace runs there (default true).
    pub dive: Option<bool>,
    pub via: Option<f32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Animate {
    /// A property or several, see `tracks`.
    pub what: Vec<String>,
    pub to: Option<f32>,
    /// Several values, evenly spread over the time.
    #[serde(default)]
    pub values: Vec<f32>,
    #[serde(default)]
    pub ease: Ease,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ease {
    #[default]
    Smooth,
    Linear,
    /// Fast start.
    Out,
    /// Overshoots a little.
    Back,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Light {
    pub nets: Vec<String>,
    /// `#rrggbb`.
    pub color: Option<String>,
    pub glow: Option<f32>,
    /// Light runs along the copper instead of a steady glow.
    #[serde(default)]
    pub pulse: bool,
    /// How visible all other copper stays, 0 to 1.
    pub others: Option<f32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Caption {
    pub text: Vec<String>,
    #[serde(default)]
    pub place: Place,
    /// Letter height in pixels of a 1080 pixel picture.
    pub size: Option<f32>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    #[default]
    Bottom,
    Top,
    Center,
    /// The left half. The board makes room.
    Left,
}

/// Color of what stands out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    #[default]
    Good,
    Bad,
    Plain,
}

/// Large type. Words between asterisks stand out.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Title {
    pub text: Vec<String>,
    #[serde(default)]
    pub place: Place,
    /// Letter height in pixels of a 1080 pixel picture.
    pub size: Option<f32>,
    #[serde(default)]
    pub tone: Tone,
}

/// Large numbers on the left.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stats {
    pub items: Vec<Stat>,
    /// Smaller lines below them.
    #[serde(default)]
    pub text: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stat {
    /// Whole numbers count up from zero.
    pub value: String,
    pub label: String,
    #[serde(default)]
    pub tone: Tone,
}

/// A flat look through the board from above.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Xray {
    pub from: String,
    /// The state which replaces it in the middle of the scene.
    pub to: Option<String>,
    /// Nets with colors, the most important one first.
    pub nets: Vec<Marked>,
    /// The side whose copper is drawn as a whole.
    #[serde(default)]
    pub side: Face,
    /// Default: the first net.
    pub focus: Option<Focus>,
    pub zoom: Option<f32>,
    /// Name of all other copper in the legend.
    pub ground: Option<String>,
}

/// Copper layers over the whole picture, one after the other.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layers {
    /// Default: the state on the board at this time.
    pub state: Option<String>,
    /// Default: each copper layer.
    #[serde(default)]
    pub pages: Vec<LayerPage>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayerPage {
    /// Counted from the top side, which is 1. Without it all layers lie over
    /// each other, without their filled areas.
    pub layer: Option<usize>,
    pub label: Option<String>,
    /// Default: that of the scene. The next page with the same layer draws
    /// only what is new.
    pub state: Option<String>,
    /// `#rrggbb`.
    pub color: Option<String>,
    /// Nets with a color of their own.
    #[serde(default)]
    pub nets: Vec<Marked>,
    /// Width of the picture in millimeters, to compare boards at one scale.
    pub width: Option<f32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Marked {
    /// One name, or several with commas which belong together.
    pub net: String,
    /// `#rrggbb`.
    pub color: String,
    /// Default: the name of the net.
    pub label: Option<String>,
}

/// The nets of `USB_DP,USB_DM`.
pub fn listed(nets: &str) -> Vec<String> {
    nets.split(',').map(|net| net.trim().to_owned()).collect()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Face {
    #[default]
    Bottom,
    Top,
}

/// The text the work started from.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    /// Markdown or plain text.
    pub file: PathBuf,
    /// Passages to mark, in the order of the text.
    #[serde(default)]
    pub marks: Vec<Mark>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mark {
    /// Exact words of the text.
    pub text: String,
    /// What the list beside the page says about it. Default: the text.
    pub label: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Action {
    /// Pictures of a later scene, before the story begins.
    Tease {
        of: Option<String>,
    },
    Title(Title),
    Stats(Stats),
    /// The size of the board, drawn along its edges.
    Measure,
    Xray(Xray),
    Layers(Layers),
    Spec(Task),
    Sheet,
    Outline,
    Parts {
        state: String,
    },
    Route(Route),
    Fly(Fly),
    Explode {
        by: f32,
    },
    /// The parts fly off and the copper layers lie down side by side.
    Spread {
        labels: Vec<String>,
    },
    /// The layers become a board again and the parts fall back onto it.
    Gather,
    Flip {
        by: f32,
    },
    Pour {
        state: Option<String>,
    },
    Mask,
    Camera(Shot),
    Animate(Animate),
    Light(Light),
    Caption(Caption),
    End {
        lines: Vec<String>,
    },
    Pause,
}

/// An action with its place on the timeline.
#[derive(Debug, Clone)]
pub struct Scene {
    pub name: String,
    pub action: Action,
    pub start: f32,
    pub time: f32,
    /// Whether the next scene waits for this one.
    pub waits: bool,
    /// Real time of the run at the start and the end of the scene.
    pub clock: Option<[f32; 2]>,
}

impl Scene {
    pub fn end(&self) -> f32 {
        self.start + self.time
    }
}

#[derive(Debug)]
pub struct Script {
    pub title: String,
    pub format: Format,
    pub states: BTreeMap<String, PathBuf>,
    pub sheets: Vec<PathBuf>,
    pub models: BTreeMap<String, PathBuf>,
    pub markings: BTreeMap<String, Marking>,
    pub metal: BTreeMap<String, String>,
    pub audio: Option<Audio>,
    pub feed: Feed,
    pub scenes: Vec<Scene>,
    /// Log lines with their absolute times.
    pub log: Vec<(f32, Line)>,
    pub end: f32,
    /// Nets whose `{covered:NET:state}` a text tells.
    pub measured: BTreeSet<String>,
}

/// Fields every scene may have.
#[derive(Debug, Default, Deserialize)]
struct Timing {
    name: Option<String>,
    /// Seconds after the start of the film.
    at: Option<f32>,
    /// Start together with the previous scene.
    #[serde(default)]
    with: bool,
    /// Start at the end of a named scene.
    after: Option<String>,
    /// Added to the start, may be negative.
    #[serde(default)]
    gap: f32,
    time: Option<f32>,
    wait: Option<bool>,
    clock: Option<[f32; 2]>,
    #[serde(default)]
    log: Vec<Line>,
}

const TIMING: [&str; 9] = [
    "name", "at", "with", "after", "gap", "time", "wait", "clock", "log",
];

const ACTIONS: &str = "tease, spec, sheet, outline, parts, route, fly, explode, join, spread, \
                       gather, flip, pour, mask, xray, layers, camera, animate, light, measure, title, stats, caption, end, \
                       pause";

/// The action with its default length and whether the next scene waits.
fn action(kind: &str, rest: Map<String, Value>) -> Result<(Action, f32, bool)> {
    fn read<T: DeserializeOwned>(rest: Map<String, Value>) -> Result<T> {
        Ok(serde_json::from_value(Value::Object(rest))?)
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Nothing {}
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct By {
        by: Option<f32>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct State {
        state: Option<String>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Labels {
        #[serde(default)]
        labels: Vec<String>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct End {
        lines: Vec<String>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Of {
        of: Option<String>,
    }
    let plain = |rest, action, time, waits| read::<Nothing>(rest).map(|_| (action, time, waits));
    Ok(match kind {
        "tease" => {
            let of = read::<Of>(rest)?.of;
            (Action::Tease { of }, 4., true)
        }
        "title" => (Action::Title(read(rest)?), 3.2, false),
        "stats" => (Action::Stats(read(rest)?), 3.6, false),
        "measure" => plain(rest, Action::Measure, 3., false)?,
        "xray" => (Action::Xray(read(rest)?), 8., true),
        "layers" => (Action::Layers(read(rest)?), 16., true),
        "spec" => (Action::Spec(read(rest)?), 7., true),
        "sheet" => plain(rest, Action::Sheet, 5.4, true)?,
        "outline" => plain(rest, Action::Outline, 1.4, true)?,
        "parts" => {
            let state = read::<State>(rest)?.state.context("`state` is missing")?;
            (Action::Parts { state }, 3.4, true)
        }
        "route" => (Action::Route(read(rest)?), 5., true),
        "fly" => (Action::Fly(read(rest)?), 6., true),
        "explode" => {
            let by = read::<By>(rest)?.by.unwrap_or(7.);
            (Action::Explode { by }, 1.6, true)
        }
        "join" => plain(rest, Action::Explode { by: 0. }, 1.3, true)?,
        "spread" => {
            let labels = read::<Labels>(rest)?.labels;
            (Action::Spread { labels }, 4.8, true)
        }
        "gather" => plain(rest, Action::Gather, 4.8, true)?,
        "flip" => {
            let by = read::<By>(rest)?.by.unwrap_or(180.);
            (Action::Flip { by }, 1.8, true)
        }
        "pour" => {
            let state = read::<State>(rest)?.state;
            (Action::Pour { state }, 2.8, true)
        }
        "mask" => plain(rest, Action::Mask, 2., true)?,
        "camera" => (Action::Camera(read(rest)?), 1.6, false),
        "animate" => (Action::Animate(read(rest)?), 0.8, false),
        "light" => (Action::Light(read(rest)?), 2., false),
        "caption" => (Action::Caption(read(rest)?), 3., false),
        "end" => {
            let lines = read::<End>(rest)?.lines;
            (Action::End { lines }, 6.5, true)
        }
        "pause" => plain(rest, Action::Pause, 0.8, true)?,
        _ => bail!("unknown action. Known: {ACTIONS}"),
    })
}

fn states_of(action: &Action) -> Vec<&String> {
    match action {
        Action::Parts { state } => vec![state],
        Action::Route(r) => vec![&r.to],
        Action::Fly(f) => vec![&f.to],
        Action::Pour { state } => state.iter().collect(),
        Action::Xray(x) => std::iter::once(&x.from).chain(&x.to).collect(),
        Action::Layers(l) => {
            let pages = l.pages.iter().filter_map(|p| p.state.as_ref());
            pages.chain(&l.state).collect()
        }
        _ => Vec::new(),
    }
}

/// The nets in all `{covered:NET:state}` of a script. Measuring one takes
/// seconds on a board with many pours.
fn measured(script: &str) -> BTreeSet<String> {
    let numbers = script.split("{covered:").skip(1);
    let nets = numbers.filter_map(|rest| rest.split_once(':'));
    nets.flat_map(|(nets, _)| listed(nets)).collect()
}

impl Script {
    pub fn load(file: &Path) -> Result<Self> {
        let base = file.parent().unwrap_or(Path::new("."));
        let text = std::fs::read_to_string(file).with_context(|| file.display().to_string())?;
        let mut script = Self::new(serde_json::from_str(&text)?)?;
        script.measured = measured(&text);
        let models = script.models.values_mut();
        let specs = script
            .scenes
            .iter_mut()
            .filter_map(|s| match &mut s.action {
                Action::Spec(task) => Some(&mut task.file),
                _ => None,
            });
        let paths = script
            .states
            .values_mut()
            .chain(&mut script.sheets)
            .chain(models.filter(|p| p.extension().is_some()))
            .chain(script.audio.as_mut().and_then(|a| a.file.as_mut()))
            .chain(specs);
        for path in paths {
            *path = base.join(&*path);
        }
        Ok(script)
    }

    fn new(raw: File) -> Result<Self> {
        let mut scenes: Vec<Scene> = Vec::new();
        let mut log = Vec::new();
        if let Some(audio) = &raw.audio {
            ensure!(
                (40. ..=220.).contains(&audio.tempo),
                "`tempo` is in beats per minute, from 40 to 220"
            );
        }
        // Cuts on the beat are what makes picture and music one thing.
        let grid = raw.audio.as_ref().map(|a| a.beat() / 2.);
        let snap = |t: f32| grid.map_or(t, |g| (t / g).round() * g);
        // Where the next scene starts, and where the previous one did.
        let (mut cursor, mut previous) = (0., 0.);
        for (i, mut fields) in raw.scenes.into_iter().enumerate() {
            let kind = match fields.remove("do") {
                Some(Value::String(kind)) => kind,
                _ => bail!("scene {}: `do` names the action. Known: {ACTIONS}", i + 1),
            };
            let place = || format!("scene {} ({kind})", i + 1);
            let mut timing = Map::new();
            for key in TIMING {
                if let Some(value) = fields.remove(key) {
                    timing.insert(key.to_owned(), value);
                }
            }
            let timing: Timing =
                serde_json::from_value(Value::Object(timing)).with_context(place)?;
            let (action, time, waits) = action(&kind, fields).map_err(|e| {
                anyhow!(
                    "{}: {e}. Every scene also takes {}",
                    place(),
                    TIMING.join(", ")
                )
            })?;
            for state in states_of(&action) {
                ensure!(
                    raw.states.contains_key(state),
                    "{}: no state {state:?} under `states`",
                    place()
                );
            }
            let start = match (timing.at, timing.with, &timing.after) {
                (Some(at), false, None) => at,
                (None, true, None) => previous,
                (None, false, Some(name)) => scenes
                    .iter()
                    .find(|s| s.name == *name)
                    .with_context(|| format!("{}: no earlier scene {name:?}", place()))?
                    .end(),
                (None, false, None) => cursor,
                _ => bail!("{}: use one of at, with and after", place()),
            } + timing.gap;
            let start = snap(start);
            let mut time = timing.time.unwrap_or(time);
            ensure!(start >= 0. && time >= 0., "{}: negative time", place());
            let waits = timing.wait.unwrap_or(waits);
            if waits && time > 0. {
                time = snap(time).max(grid.unwrap_or(0.));
            }
            previous = start;
            if waits {
                cursor = f32::max(cursor, start + time);
            }
            log.extend(timing.log.into_iter().map(|l| (start + l.at, l)));
            scenes.push(Scene {
                name: timing.name.unwrap_or_else(|| kind.clone()),
                action,
                start,
                time,
                waits,
                clock: timing.clock,
            });
        }
        ensure!(!scenes.is_empty(), "no scenes");
        log.sort_by(|a, b| a.0.total_cmp(&b.0));
        Ok(Self {
            title: raw.title,
            format: raw.format,
            states: raw.states,
            sheets: match raw.sheet {
                Some(Pages::One(page)) => vec![page],
                Some(Pages::Many(pages)) => pages,
                None => Vec::new(),
            },
            models: raw.models,
            markings: raw.markings,
            metal: raw.metal,
            audio: raw.audio,
            feed: raw.log,
            scenes,
            log,
            end: cursor,
            measured: BTreeSet::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn script(scenes: Value) -> Result<Script> {
        let raw = json!({"states":{"a":"a.lpp"},"scenes":scenes});
        Script::new(serde_json::from_value(raw)?)
    }

    #[test]
    fn scenes_follow_each_other_and_can_overlap() {
        let s = script(json!([
            {"do":"outline","time":1},
            {"do":"parts","state":"a","time":3,"gap":-0.5,"name":"drop"},
            {"do":"camera","yaw":10,"with":true,"time":9},
            {"do":"pause","time":1},
            {"do":"mask","after":"drop","time":1},
            {"do":"caption","text":["x"],"at":7}
        ]))
        .unwrap();
        let starts: Vec<f32> = s.scenes.iter().map(|s| s.start).collect();
        assert_eq!(starts, [0., 0.5, 0.5, 3.5, 3.5, 7.]);
        // A camera move or a caption does not make the film longer.
        assert_eq!(s.end, 4.5);
    }

    #[test]
    fn a_schematic_has_one_page_or_several() {
        let sheets = |sheet: Value| {
            let raw = json!({"states":{"a":"a.lpp"},"sheet":sheet,"scenes":[{"do":"sheet"}]});
            Script::new(serde_json::from_value(raw).unwrap())
                .unwrap()
                .sheets
        };
        assert_eq!(sheets(json!("a.svg")), [PathBuf::from("a.svg")]);
        assert_eq!(sheets(json!(["a.svg", "b.svg"])).len(), 2);
        assert!(sheets(json!(null)).is_empty());
    }

    #[test]
    fn only_nets_named_in_texts_are_measured() {
        let script = r#"["{covered:USB_DP,USB_DM:a} of {vias:a}","{covered:SCL:b}"]"#;
        let nets: Vec<_> = measured(script).into_iter().collect();
        assert_eq!(nets, ["SCL", "USB_DM", "USB_DP"]);
    }

    #[test]
    fn with_audio_scenes_start_and_end_on_half_beats() {
        let raw = json!({"states":{"a":"a.lpp"},"audio":{"tempo":120},"scenes":[
            {"do":"outline","time":1.4},
            {"do":"parts","state":"a","time":3.4,"gap":-0.4},
            {"do":"camera","yaw":10,"with":true,"time":1.33},
            {"do":"pause","time":0.05}
        ]});
        let s = Script::new(serde_json::from_value(raw).unwrap()).unwrap();
        let times: Vec<_> = s.scenes.iter().map(|s| (s.start, s.time)).collect();
        // A camera move keeps its length, and nothing is shorter than a half beat.
        assert_eq!(times, [(0., 1.5), (1., 3.5), (1., 1.33), (4.5, 0.25)]);
    }

    #[test]
    fn mistakes_name_the_scene_and_the_known_fields() {
        let error = |scenes| script(scenes).unwrap_err().to_string();
        let unknown = error(json!([{"do":"dance"}]));
        assert!(unknown.contains("scene 1 (dance)") && unknown.contains("explode"));
        let field = error(json!([{"do":"pause"},{"do":"route","to":"a","styel":"flow"}]));
        assert!(
            field.contains("scene 2 (route)") && field.contains("`style`"),
            "{field}"
        );
        assert!(error(json!([{"do":"route","to":"b"}])).contains("no state \"b\""));
        assert!(error(json!([{"do":"pause","at":1,"with":true}])).contains("use one of"));
        assert!(error(json!([{"do":"pause","after":"x"}])).contains("no earlier scene"));
        // Both states of an X-ray have to be there.
        let xray = json!([{"do":"xray","from":"a","to":"b","nets":[]}]);
        assert!(error(xray).contains("no state \"b\""));
    }

    #[test]
    fn texts_lie_over_the_scenes_and_looks_take_their_time() {
        let s = script(json!([
            {"do":"tease","of":"hero"},
            {"do":"title","text":["An *agent*"],"place":"left","tone":"bad","with":true},
            {"do":"xray","from":"a","nets":[{"net":"N","color":"#ffffff"}],"time":6},
            {"do":"stats","items":[{"value":"3","label":"vias"}],"with":true},
            {"do":"measure"},
            {"do":"camera","name":"hero","yaw":5,"wait":true}
        ]))
        .unwrap();
        let starts: Vec<f32> = s.scenes.iter().map(|s| s.start).collect();
        assert_eq!(starts, [0., 0., 4., 4., 10., 10.]);
        let Action::Title(title) = &s.scenes[1].action else {
            panic!("no title");
        };
        assert_eq!((title.place, title.tone), (Place::Left, Tone::Bad));
        assert_eq!(s.feed, Feed::Panel);
    }

    #[test]
    fn the_guide_names_every_action_and_its_example_works() {
        let guide = include_str!("../README.md");
        for action in ACTIONS.split(',') {
            let action = format!("`{}`", action.trim());
            assert!(guide.contains(&action), "{action}");
        }
        for (name, _) in crate::tracks::LAYERS {
            assert!(guide.contains(&format!("`{name}`")), "{name}");
        }
        let example = guide.split("```json").nth(1).unwrap();
        let example = example.split("```").next().unwrap();
        let script = Script::new(serde_json::from_str(example).unwrap()).unwrap();
        assert_eq!(script.scenes.len(), 3);
    }
}
