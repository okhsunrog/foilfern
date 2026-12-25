//! Writes the sound of a film at the loudness that players expect.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, ensure};
use hound::{SampleFormat, WavSpec, WavWriter};

use crate::film::Film;
use crate::score;
use crate::script::Sounds;
use crate::synth::{RATE, Stereo};

/// Loudness of videos on the large platforms, in LUFS, and that of a film
/// with few sounds. Held chords are louder than their number says.
const TARGET: f32 = -14.;
const QUIET: f32 = -17.;

pub fn write(sound: &Stereo, file: &Path) -> Result<()> {
    let spec = WavSpec {
        channels: 2,
        sample_rate: RATE as u32,
        bits_per_sample: 32,
        sample_format: SampleFormat::Float,
    };
    let mut writer = WavWriter::create(file, spec).with_context(|| file.display().to_string())?;
    for (left, right) in sound.left.iter().zip(&sound.right) {
        writer.write_sample(*left)?;
        writer.write_sample(*right)?;
    }
    writer.finalize()?;
    Ok(())
}

/// Loudness of a file over its whole length, in LUFS.
pub fn loudness(file: &Path) -> Result<f32> {
    let output = Command::new("ffmpeg")
        .args(["-hide_banner", "-nostats", "-i"])
        .arg(file)
        .args(["-af", "ebur128=framelog=quiet", "-f", "null", "-"])
        .output()
        .context("ffmpeg, which has to be on PATH")?;
    let text = String::from_utf8_lossy(&output.stderr);
    let summary = text.rsplit_once("Integrated loudness:");
    summary
        .and_then(|(_, rest)| rest.split_once("I:"))
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .and_then(|value| value.parse().ok())
        .with_context(|| format!("no loudness of {}: {text}", file.display()))
}

/// Writes the sound from second `from` to `to`. The extension of `out`
/// chooses the format. With `stems`, music and effects are also written on
/// their own, before their loudness is changed.
pub fn master(film: &Film, out: &Path, from: f32, to: f32, stems: Option<&Path>) -> Result<()> {
    let mix = score::mix(film)?;
    if let Some(dir) = stems {
        for (name, sound) in [("music", &mix.music), ("effects", &mix.effects)] {
            let file = dir.join(format!("{name}.wav"));
            write(sound, &file)?;
            eprintln!("{name}: {:.1} LUFS", loudness(&file)?);
        }
    }
    let sum = mix.sum();
    let raw = out.with_extension("raw.wav");
    write(&sum, &raw)?;
    let now = loudness(&raw)?;
    let audio = film.script.audio.as_ref();
    let many = audio.is_some_and(|a| a.sounds == Sounds::Many);
    let gain = if many { TARGET } else { QUIET } - now;
    let status = Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-i"])
        .arg(&raw)
        .args(["-ss", &from.to_string(), "-t", &(to - from).to_string()])
        .args([
            "-af",
            // Nothing plays below 28 Hz, it would only cost loudness.
            &format!(
                "highpass=f=28,volume={gain}dB,treble=g=1.5:f=6000,alimiter=limit=0.8:attack=4:release=70:level=disabled:latency=true"
            ),
        ])
        .arg(out)
        .status()?;
    std::fs::remove_file(&raw)?;
    ensure!(status.success(), "ffmpeg could not write the sound");
    eprintln!(
        "sound: peak {:.2} and {now:.1} LUFS, changed by {gain:.1} dB",
        sum.peak()
    );
    Ok(())
}
