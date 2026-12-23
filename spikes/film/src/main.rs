//! Makes a film of how a board came to be: a script names recorded board
//! states and the scenes between them. See README.md.

mod board;
mod film;
mod growth;
mod master;
mod overlay;
mod paint;
mod props;
mod render;
mod score;
mod script;
mod shapes;
mod sheet;
mod spec;
mod stage;
mod synth;
mod titles;
mod tracks;
mod xray;

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use resvg::{tiny_skia, usvg};
use tiny_skia::{IntSize, Pixmap, PixmapPaint, Transform};

use film::Film;
use master::master;
use paint::Painter;
use render::{Cut, render};
use script::{Action, Script};
use stage::Stage;

/// Makes a film of how a board came to be.
#[derive(Debug, Parser)]
struct Cli {
    #[command(subcommand)]
    command: Task,
}

#[derive(Debug, Subcommand)]
enum Task {
    /// Read the script and print the timeline.
    Check { script: PathBuf },
    /// Write the visible trace and via counts per frame as JSON for external titles.
    Counts {
        script: PathBuf,
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u32).range(1..=240))]
        fps: u32,
    },
    /// One small picture per scene on a single sheet.
    Board {
        script: PathBuf,
        /// PNG file.
        out: PathBuf,
        /// Pictures per scene.
        #[arg(long, default_value_t = 2)]
        per_scene: usize,
    },
    /// Single pictures.
    Still {
        script: PathBuf,
        /// Directory for the pictures.
        dir: PathBuf,
        /// Seconds after the start.
        #[arg(required = true)]
        times: Vec<f32>,
        /// Pixels of the short side.
        #[arg(long, default_value_t = 720)]
        size: u32,
    },
    /// Only the sound. Needs ffmpeg on PATH.
    Sound {
        script: PathBuf,
        /// WAV, M4A or another audio file.
        out: PathBuf,
        /// Directory for music and effects on their own.
        #[arg(long)]
        stems: Option<PathBuf>,
    },
    /// The film. Needs ffmpeg on PATH.
    Render {
        script: PathBuf,
        /// MP4 file.
        out: PathBuf,
        /// Small and with few pictures per second.
        #[arg(long)]
        draft: bool,
        /// Pixels of the short side (default 1080, draft 360).
        #[arg(long)]
        size: Option<u32>,
        /// Pictures per second (default 30, draft 12).
        #[arg(long)]
        fps: Option<u32>,
        /// Only from this second.
        #[arg(long, default_value_t = 0.)]
        from: f32,
        /// Only up to this second.
        #[arg(long)]
        to: Option<f32>,
    },
}

fn load(file: &Path) -> Result<Film> {
    let film = Film::new(Script::load(file)?)?;
    for note in &film.notes {
        eprintln!("note: {note}");
    }
    Ok(film)
}

fn timeline(film: &Film) {
    println!("{:.1} seconds", film.duration());
    for (i, s) in film.script.scenes.iter().enumerate() {
        let side = if s.waits { ' ' } else { '|' };
        // Bar and beat, both from 1. A new part sounds best on beat 1.
        let place = film.script.audio.as_ref().map_or(String::new(), |a| {
            let beats = (s.start / a.beat() * 2.).round() / 2.;
            format!("{:>3}/{:<3}", (beats / 4.) as u32 + 1, beats % 4. + 1.)
        });
        println!(
            "{:>3} {side} {:>5.1} - {:>5.1}  {place} {}",
            i + 1,
            s.start,
            s.end(),
            s.name
        );
    }
}

fn save(frame: Vec<u8>, (w, h): (u32, u32), file: &Path) -> Result<()> {
    let size = IntSize::from_wh(w, h).context("size")?;
    let map = Pixmap::from_vec(frame, size).context("frame")?;
    map.save_png(file)
        .with_context(|| file.display().to_string())
}

/// The storyboard: pictures of all scenes with their times and names.
fn board(film: &Film, out: &Path, per_scene: usize) -> Result<()> {
    let size = film.script.format.size(270);
    let mut stage = Stage::new(size.0, size.1)?;
    let painter = Painter::new(film, &mut stage)?;
    let mut shots = Vec::new();
    for (i, s) in film.script.scenes.iter().enumerate() {
        // Texts are complete before the end of their time.
        let text = matches!(
            s.action,
            Action::Caption(_) | Action::Title(_) | Action::Stats(_) | Action::Measure
        );
        if text {
            shots.push((s.start + s.time * 0.65, format!("{} {}", i + 1, s.name)));
            continue;
        }
        // Camera moves and the like show up in the scenes beside them.
        if !s.waits {
            continue;
        }
        for k in 1..=per_scene {
            let at = s.start + s.time * k as f32 / per_scene as f32;
            let at = (at - 0.02).clamp(0., film.duration());
            shots.push((at, format!("{} {}", i + 1, s.name)));
        }
    }
    let columns = (1920 / size.0).max(1) as usize;
    let rows = shots.len().div_ceil(columns);
    let (w, h) = (size.0 + 8, size.1 + 26);
    let mut sheet = Pixmap::new(w * columns as u32, h * rows as u32).context("too many scenes")?;
    sheet.fill(tiny_skia::Color::from_rgba8(5, 7, 10, 255));
    let mut options = usvg::Options::default();
    options.fontdb_mut().load_system_fonts();
    for (i, (at, name)) in shots.iter().enumerate() {
        let (x, y) = ((i % columns) as u32 * w, (i / columns) as u32 * h);
        let frame = painter.picture(&mut stage, *at)?;
        let map = Pixmap::from_vec(frame, IntSize::from_wh(size.0, size.1).context("size")?)
            .context("frame")?;
        let paint = PixmapPaint::default();
        let place = Transform::identity();
        sheet.draw_pixmap(
            x as i32 + 4,
            y as i32 + 22,
            map.as_ref(),
            &paint,
            place,
            None,
        );
        let label = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="22"><text x="6" y="16" font-family="monospace" font-size="13" fill="#cfdbe4">{at:.1} s   {name}</text></svg>"##
        );
        let label = usvg::Tree::from_str(&label, &options)?;
        let place = Transform::from_translate(x as f32, y as f32);
        resvg::render(&label, place, &mut sheet.as_mut());
    }
    sheet
        .save_png(out)
        .with_context(|| out.display().to_string())
}

/// Makes the directories the results go to, before any work is done.
fn prepare(task: &Task) -> Result<()> {
    let (dir, file) = match task {
        Task::Check { .. } | Task::Counts { .. } => (None, None),
        Task::Still { dir, .. } => (Some(dir), None),
        Task::Sound { out, stems, .. } => (stems.as_ref(), Some(out)),
        Task::Board { out, .. } | Task::Render { out, .. } => (None, Some(out)),
    };
    let parent = file.and_then(|f| f.parent());
    for dir in dir.map(PathBuf::as_path).into_iter().chain(parent) {
        fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let task = Cli::parse().command;
    prepare(&task)?;
    match task {
        Task::Check { script } => timeline(&load(&script)?),
        Task::Counts { script, fps } => {
            let film = load(&script)?;
            let fps = fps as f32;
            let frames = (film.duration() * fps).round().max(1.) as u32;
            let mut output = std::io::stdout().lock();
            use std::io::Write;
            write!(output, "[")?;
            for i in 0..frames {
                if i > 0 {
                    write!(output, ",")?;
                }
                serde_json::to_writer(&mut output, &film.counts(i as f32 / fps))?;
            }
            writeln!(output, "]")?;
        }
        Task::Board {
            script,
            out,
            per_scene,
        } => board(&load(&script)?, &out, per_scene.clamp(1, 6))?,
        Task::Still {
            script,
            dir,
            times,
            size,
        } => {
            let film = load(&script)?;
            let size = film.script.format.size(size);
            let mut stage = Stage::new(size.0, size.1)?;
            let painter = Painter::new(&film, &mut stage)?;
            for t in times {
                let frame = painter.picture(&mut stage, t)?;
                save(frame, size, &dir.join(format!("still-{t:05.1}.png")))?;
            }
        }
        Task::Sound { script, out, stems } => {
            let film = load(&script)?;
            if film.script.audio.is_none() {
                bail!("the script has no `audio`");
            }
            master(&film, &out, 0., film.duration(), stems.as_deref())?;
        }
        Task::Render {
            script,
            out,
            draft,
            size,
            fps,
            from,
            to,
        } => {
            let film = load(&script)?;
            let (small, few) = if draft { (360, 12) } else { (1080, 30) };
            let to = to.unwrap_or(film.duration()).min(film.duration());
            let cut = Cut {
                size: size.unwrap_or(small),
                fps: fps.unwrap_or(few),
                from,
                to,
            };
            render(&film, &out, cut)?;
        }
    }
    Ok(())
}
