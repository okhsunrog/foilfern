//! Local PNG delivery. Paths come only from the CLI, never from tool output.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use base64::Engine;
use serde_json::{Value, json};

use super::{Call, Command};

pub(super) enum Output {
    Inline,
    First(String),
    Directory { path: String, batch: bool },
}

impl Output {
    pub(super) fn from_command(command: &Command) -> Result<Self, String> {
        Ok(match command {
            Command::Call {
                tool,
                png: Some(path),
                ..
            } => {
                if !matches!(tool.as_str(), "design_preview" | "design_review" | "render") {
                    return Err(
                        "--png requires call design_preview, design_review or render".into(),
                    );
                }
                Self::First(path.clone())
            }
            Command::Call {
                png_dir: Some(path),
                ..
            } => Self::Directory {
                path: path.clone(),
                batch: false,
            },
            Command::Batch {
                png_dir: Some(path),
                ..
            } => Self::Directory {
                path: path.clone(),
                batch: true,
            },
            _ => Self::Inline,
        })
    }

    pub(super) fn prepare(&self, calls: &[Call]) -> Result<(), String> {
        match self {
            // Reserve the destination before any batch call can change a project.
            Self::Directory { path, batch: true } => create_dir(path),
            Self::Directory { batch: false, .. } => {
                let [call] = calls else {
                    return Err("Expected one tool call".into());
                };
                let dry_run = call.arguments.get("dry_run") == Some(&Value::Bool(true));
                match call.tool.as_str() {
                    "design_preview" | "design_review" | "render" | "docs_query"
                    | "part_create_preview" | "routing_diagnose" => Ok(()),
                    "part_import" if dry_run => Ok(()),
                    _ => Err(
                        "--png-dir requires a tool that returns PNGs. For part_import set dry_run:true."
                            .into(),
                    ),
                }
            }
            _ => Ok(()),
        }
    }

    pub(super) fn extract(&self, call: usize, response: &mut Value) -> Result<(), String> {
        if matches!(self, Self::Inline) || response["isError"] == true {
            return Ok(());
        }
        if matches!(self, Self::First(_))
            && response["structuredContent"]["result"]["pages"]
                .as_array()
                .is_some_and(|pages| pages.len() > 1)
        {
            return Err("--png requires a single review page. Use --png-dir for all pages.".into());
        }
        let blocks = response["content"]
            .as_array_mut()
            .ok_or("Missing MCP content")?;
        let is_png = |v: &Value| v["type"] == "image" && v["mimeType"] == "image/png";
        let Some(first) = blocks.iter().position(is_png) else {
            return if matches!(self, Self::Directory { batch: true, .. }) {
                Ok(())
            } else {
                Err("No PNG in the tool response. Check whether images are enabled.".into())
            };
        };
        match self {
            Self::Inline => (),
            Self::First(path) => {
                save(&blocks[first], Path::new(path))?;
                blocks.remove(first);
                response["structuredContent"]["result"]["png_path"] = json!(path);
            }
            Self::Directory { path, batch } => {
                if !batch {
                    create_dir(path)?;
                }
                let mut files = Vec::<PathBuf>::new();
                for image in blocks.iter().filter(|v| is_png(v)) {
                    let i = files.len();
                    let name = if *batch {
                        format!("{call:03}-{i:03}.png")
                    } else {
                        format!("{i:03}.png")
                    };
                    let file = Path::new(path).join(name);
                    if let Err(error) = save(image, &file) {
                        // Only remove files from this row. Earlier rows may already be in use.
                        for file in files {
                            let _ = fs::remove_file(file);
                        }
                        if !batch {
                            let _ = fs::remove_dir(path);
                        }
                        return Err(error);
                    }
                    files.push(file);
                }
                blocks.retain(|v| !is_png(v));
                response["structuredContent"]["result"]["png_paths"] = json!(files);
            }
        }
        Ok(())
    }
}

/// An empty directory is as good as a new one. Another one has files which
/// the new images could be mistaken for.
fn create_dir(path: &str) -> Result<(), String> {
    match fs::read_dir(path) {
        Ok(mut files) => match files.next() {
            None => Ok(()),
            Some(_) => Err(format!(
                "The PNG directory {path} is not empty. Name a new one."
            )),
        },
        Err(_) => {
            fs::create_dir(path).map_err(|e| format!("cannot create PNG directory {path}: {e}"))
        }
    }
}

fn save(block: &Value, path: &Path) -> Result<(), String> {
    let data = block["data"].as_str().ok_or("Missing PNG data")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|e| e.to_string())?;
    // A short write must not leave a truncated drawing at the requested path.
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    tempfile::NamedTempFile::new_in(parent)
        .and_then(|mut file| {
            file.write_all(&bytes)?;
            file.persist_noclobber(path).map_err(|e| e.error)
        })
        .map(|_| ())
        .map_err(|e| format!("cannot create PNG {}: {e}", path.display()))
}
