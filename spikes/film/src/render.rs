//! Renders a film to a file. The file gets its name when it is complete. If
//! the driver resets the GPU meanwhile, rendering goes on at the first missing
//! picture.

use std::any::Any;
use std::collections::VecDeque;
use std::fs;
use std::io::Write;
use std::mem::ManuallyDrop;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::{self, ScopedJoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};

use crate::film::Film;
use crate::master::master;
use crate::paint::Painter;
use crate::stage::Stage;

/// Pictures which get their texts at the same time.
const PARALLEL: usize = 6;
/// Losses of the GPU in a row without a single new picture.
const LOSSES: u32 = 3;
/// Time for the driver after the first of them, longer after the next. A new
/// start within three seconds hung at once, again and again.
const PAUSE: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 15_000 });

/// The part of a film to render and its format.
#[derive(Debug, Clone, Copy)]
pub struct Cut {
    pub size: u32,
    pub fps: u32,
    pub from: f32,
    pub to: f32,
}

/// Where the time went.
#[derive(Debug, Default)]
struct Spent {
    scene: Duration,
    gpu: Duration,
    output: Duration,
}

pub fn render(film: &Film, out: &Path, cut: Cut) -> Result<()> {
    let sound = out.with_extension("sound.wav");
    let part = unfinished(out);
    let result = encode(film, &part, &sound, cut);
    if sound.exists() {
        fs::remove_file(&sound)?;
    }
    if result.is_err() {
        if part.exists() {
            fs::remove_file(&part)?;
        }
        return result;
    }
    fs::rename(&part, out).with_context(|| out.display().to_string())
}

/// `film.mp4` is `film.part.mp4` until it is complete.
fn unfinished(out: &Path) -> PathBuf {
    let ending = out.extension().and_then(|e| e.to_str()).unwrap_or("mp4");
    out.with_extension(format!("part.{ending}"))
}

fn encode(film: &Film, out: &Path, sound: &Path, cut: Cut) -> Result<()> {
    let (w, h) = film.script.format.size(cut.size);
    let mut encoder = Command::new("ffmpeg");
    encoder
        .args(["-y", "-loglevel", "error", "-f", "rawvideo", "-pix_fmt"])
        .args(["rgba", "-s", &format!("{w}x{h}"), "-r"])
        .args([&cut.fps.to_string(), "-i", "-"]);
    if film.script.audio.is_some() {
        master(film, sound, cut.from, cut.to, None)?;
        encoder
            .arg("-i")
            .arg(sound)
            .args(["-c:a", "aac", "-b:a", "256k"]);
    }
    let mut encoder = encoder
        .args(["-c:v", "libx264", "-preset", "medium", "-crf", "17"])
        .args(["-pix_fmt", "yuv420p", "-movflags", "+faststart"])
        .arg(out)
        .stdin(Stdio::piped())
        .spawn()
        .context("ffmpeg, which has to be on PATH")?;
    let mut pipe = encoder.stdin.take().context("ffmpeg input")?;
    let count = ((cut.to - cut.from) * cut.fps as f32).round().max(1.) as u32;
    let start = Instant::now();
    let mut spent = Spent::default();
    let drawn = persist(count, |written| {
        let first = *written;
        // Dropping the parts of a lost GPU panics again and ends the process.
        let mut stage = ManuallyDrop::new(Stage::new(w, h)?);
        let painter = Painter::new(film, &mut stage)?;
        let mut sink = |picture: Vec<u8>| {
            pipe.write_all(&picture)?;
            *written += 1;
            if written.is_multiple_of(100) {
                let seconds = start.elapsed().as_secs_f32();
                eprintln!("{written}/{count} frames, {seconds:.0} s");
            }
            Ok(())
        };
        draw(
            &mut stage, &painter, first, count, cut, &mut spent, &mut sink,
        )?;
        drop(ManuallyDrop::into_inner(stage));
        Ok(())
    });
    drop(pipe);
    let encoded = encoder.wait()?;
    drawn?;
    if !encoded.success() {
        bail!("ffmpeg failed");
    }
    eprintln!(
        "{count} frames in {:.0} s: {:.0} s for the scenes, {:.0} s for the GPU, {:.0} s waiting for texts and encoder",
        start.elapsed().as_secs_f32(),
        spent.scene.as_secs_f32(),
        spent.gpu.as_secs_f32(),
        spent.output.as_secs_f32()
    );
    Ok(())
}

/// Calls `attempt` with the number of written pictures until there are
/// `count`. Only a lost GPU is worth another attempt.
fn persist(count: u32, mut attempt: impl FnMut(&mut u32) -> Result<()>) -> Result<()> {
    let mut written = 0;
    let mut losses = 0;
    while written < count {
        let before = written;
        let (error, again) = match catch_unwind(AssertUnwindSafe(|| attempt(&mut written))) {
            Ok(Ok(())) if written < count => bail!("only {written} of {count} pictures"),
            Ok(Ok(())) => break,
            Ok(Err(error)) => {
                let again = lost(&error);
                (error, again)
            }
            // Only the renderer panics, with other words each time.
            Err(panic) => (anyhow!("{}", words(panic.as_ref())), true),
        };
        losses = if written > before { 1 } else { losses + 1 };
        if !again || losses > LOSSES {
            return Err(error.context(format!("picture {written} of {count}")));
        }
        eprintln!("The GPU was lost at picture {written}. Starting it again.");
        thread::sleep(PAUSE * losses);
    }
    Ok(())
}

fn words(panic: &(dyn Any + Send)) -> String {
    let text = panic.downcast_ref::<String>().map(String::as_str);
    text.or(panic.downcast_ref::<&str>().copied())
        .unwrap_or("the renderer stopped")
        .to_owned()
}

/// Whether an error comes from the driver and not from the script or a file.
fn lost(error: &anyhow::Error) -> bool {
    let text = format!("{error:#}").to_lowercase();
    ["device is lost", "device lost", "gpu"]
        .iter()
        .any(|sign| text.contains(sign))
}

/// Draws the pictures from `first` on. The GPU draws the next picture while
/// the texts go onto the last ones.
fn draw(
    stage: &mut Stage,
    painter: &Painter,
    first: u32,
    count: u32,
    cut: Cut,
    spent: &mut Spent,
    sink: &mut dyn FnMut(Vec<u8>) -> Result<()>,
) -> Result<()> {
    let time = |i: u32| cut.from + i as f32 / cut.fps as f32;
    thread::scope(|scope| -> Result<()> {
        let mut open: VecDeque<ScopedJoinHandle<'_, Result<Vec<u8>>>> = VecDeque::new();
        let mut write = |picture: ScopedJoinHandle<'_, Result<Vec<u8>>>| -> Result<()> {
            let Ok(picture) = picture.join() else {
                bail!("drawing the texts failed");
            };
            sink(picture?)
        };
        let (mut sent, mut done) = (first, first);
        while done < count {
            let clock = Instant::now();
            if sent < count {
                painter.apply(stage, time(sent))?;
            }
            let applied = Instant::now();
            spent.scene += applied - clock;
            let mut ready = if sent < count {
                stage.send()?;
                sent += 1;
                stage.take()
            } else {
                stage.finish()?
            };
            spent.gpu += applied.elapsed();
            while let Some(frame) = ready {
                let t = time(done);
                open.push_back(scope.spawn(move || painter.finish(frame, t)));
                done += 1;
                ready = stage.take();
            }
            let clock = Instant::now();
            while open.len() > PARALLEL
                && let Some(picture) = open.pop_front()
            {
                write(picture)?;
            }
            spent.output += clock.elapsed();
        }
        open.into_iter().try_for_each(write)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lost_gpu_starts_again_at_the_first_missing_picture() {
        let mut starts = Vec::new();
        persist(10, |written| {
            starts.push(*written);
            match starts.len() {
                1 => *written = 4,
                2 => bail!("GPU frame readback timed out"),
                3 => {
                    *written = 7;
                    panic!("Failed to map buffer: BufferAsyncError");
                }
                _ => *written = 10,
            }
            if *written < 10 {
                bail!("Parent device is lost");
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(starts, [0, 4, 4, 7]);
    }

    #[test]
    fn other_errors_and_a_dead_gpu_end_the_film() {
        let mut calls = 0;
        let error = persist(10, |_| {
            calls += 1;
            bail!("no net \"X\"")
        });
        assert!(format!("{:#}", error.unwrap_err()).contains("no net"));
        assert_eq!(calls, 1);
        let mut calls = 0;
        assert!(
            persist(10, |_| {
                calls += 1;
                bail!("Parent device is lost")
            })
            .is_err()
        );
        assert_eq!(calls, LOSSES + 1);
        assert!(persist(3, |_| Ok(())).is_err());
    }

    #[test]
    fn a_film_has_another_name_until_it_is_complete() {
        assert_eq!(
            unfinished(Path::new("a/film.mp4")),
            Path::new("a/film.part.mp4")
        );
    }
}
