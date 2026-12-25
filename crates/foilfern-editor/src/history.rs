//! The undo history and the checkpoints of a project on disk, in
//! `.foilfern/` of the project directory (no upstream counterpart: upstream
//! forgets the history when it closes a project).
//!
//! Every program which opens a project shares them: the desktop app, the
//! MCP server and each run of the command line. Upstream ignores the
//! directory, and archives (`*.lppz`) leave it out.
//!
//! - `history.json` lists the undo steps and the hashes of the files they
//!   belong to. [`OpenProject::save()`](crate::OpenProject::save) writes it
//!   after the project. `steps/` has the reversible operations of each step,
//!   read only when it is undone or redone.
//! - `checkpoints/NAME.json` is a named state: the hashes of all native
//!   files. It does not depend on the history or on this program's version.
//! - `objects/` has the contents by hash, so equal files are stored once.
//!
//! If another program changed the project since the last save, the steps do
//! not fit its files any more. The previous contents are known, so this
//! change becomes a step of its own and the older ones stay usable.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use foilfern_core::fileio::{FilePath, file_utils};
use foilfern_core::project::{Project, ProjectFiles};
use foilfern_core::types::Uuid;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::saved_operation::SavedOperation;
use crate::undo_stack::StoredStep;
use crate::{Error, Operation, Result, UndoStack};

/// The directory below the project directory.
pub const HISTORY_DIRECTORY: &str = ".foilfern";
const FORMAT: u32 = 1;
/// Older steps are forgotten.
const MAX_STEPS: usize = 200;
const MAX_STEP_BYTES: u64 = 64 * 1024 * 1024;
/// Largest decompressed object or step.
const MAX_CONTENT: u64 = 512 * 1024 * 1024;

/// Hashes of project files by path.
type Manifest = BTreeMap<String, String>;

#[derive(Debug, Serialize, Deserialize)]
struct Index {
    format: u32,
    project: Uuid,
    next_id: u64,
    /// Number of done steps.
    done: usize,
    steps: Vec<IndexStep>,
    /// The project files at the last save.
    files: Manifest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IndexStep {
    id: u64,
    text: String,
    created: DateTime<Utc>,
    file: String,
}

/// A named state of a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    format: u32,
    project: Uuid,
    /// The name, unique in the project.
    pub name: String,
    /// What the state is good for.
    pub note: Option<String>,
    /// When it was created.
    pub created: DateTime<Utc>,
    files: Manifest,
}

/// Access to `.foilfern/` of an open, locked project.
#[derive(Debug)]
pub struct ProjectHistory {
    root: PathBuf,
}

fn failed(path: &Path, error: impl std::fmt::Display) -> Error {
    Error::History(format!("{}: {error}", path.display()))
}

fn hash(content: &[u8]) -> String {
    Sha256::digest(content)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn compress(path: &Path, content: &[u8]) -> Result<()> {
    let write = || -> std::io::Result<()> {
        let folder = path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(folder)?;
        // Not synced: every reader checks the content.
        let mut file = tempfile::NamedTempFile::new_in(folder)?;
        let mut encoder = ZlibEncoder::new(&mut file, Compression::fast());
        encoder.write_all(content)?;
        encoder.finish()?;
        file.persist(path).map_err(|e| e.error)?;
        Ok(())
    };
    write().map_err(|e| failed(path, e))
}

fn decompress(path: &Path) -> Result<Vec<u8>> {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut content = Vec::new();
        ZlibDecoder::new(std::fs::File::open(path)?)
            .take(MAX_CONTENT)
            .read_to_end(&mut content)?;
        Ok(content)
    };
    read().map_err(|e| failed(path, e))
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let content = match std::fs::read(path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failed(path, e)),
    };
    serde_json::from_slice(&content)
        .map(Some)
        .map_err(|e| failed(path, e))
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let content = serde_json::to_vec(value).map_err(|e| failed(path, e))?;
    let file = FilePath::new(path).ok_or_else(|| failed(path, "invalid path"))?;
    Ok(file_utils::write_file(&file, &content)?)
}

/// The operations of a saved step.
pub(crate) fn read_step(path: &Path) -> Result<Vec<Operation>> {
    let steps: Vec<SavedOperation> =
        serde_json::from_slice(&decompress(path)?).map_err(|e| failed(path, e))?;
    steps.into_iter().map(SavedOperation::restore).collect()
}

/// Library elements and fonts are large and only change through Foilfern or
/// a library update, so the last save keeps just their hashes.
fn is_large(path: &str) -> bool {
    path.starts_with("library/") || path.starts_with("resources/")
}

fn check_name(name: &str) -> Result<()> {
    let valid = (1..=64).contains(&name.len())
        && !name.starts_with('.')
        && name.trim() == name
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b' '));
    if valid {
        Ok(())
    } else {
        Err(Error::InvalidArgument(format!(
            "Invalid checkpoint name {name:?}. Use 1-64 ASCII letters, digits, spaces, dots, \
             dashes or underscores."
        )))
    }
}

impl ProjectHistory {
    /// The history of the project in `directory`.
    pub fn new(directory: &FilePath) -> Self {
        Self {
            root: directory.as_path().join(HISTORY_DIRECTORY),
        }
    }

    fn index(&self) -> PathBuf {
        self.root.join("history.json")
    }

    fn object(&self, hash: &str) -> PathBuf {
        let (folder, name) = hash.split_at_checked(2).unwrap_or(("", hash));
        self.root.join("objects").join(folder).join(name)
    }

    fn checkpoint(&self, name: &str) -> PathBuf {
        self.root.join("checkpoints").join(format!("{name}.json"))
    }

    fn prepare(&self) -> Result<()> {
        let ignore = self.root.join(".gitignore");
        if !ignore.exists() {
            std::fs::create_dir_all(&self.root).map_err(|e| failed(&self.root, e))?;
            std::fs::write(&ignore, "*\n").map_err(|e| failed(&ignore, e))?;
        }
        Ok(())
    }

    fn store(&self, content: &[u8]) -> Result<String> {
        let hash = hash(content);
        let path = self.object(&hash);
        if !path.exists() {
            compress(&path, content)?;
        }
        Ok(hash)
    }

    fn fetch(&self, expected: &str) -> Result<Vec<u8>> {
        let path = self.object(expected);
        let content = decompress(&path)?;
        if hash(&content) != expected {
            return Err(failed(&path, "the stored content is damaged"));
        }
        Ok(content)
    }

    /// Restores the undo steps of the last save. `project` must have been
    /// opened just now. The message tells about steps which are lost, or
    /// about a change by another program.
    pub(crate) fn load(&self, project: &Project) -> Result<(UndoStack, Option<String>)> {
        let Some(index) = read_json::<Index>(&self.index())? else {
            return Ok((UndoStack::new(), None));
        };
        if index.format != FORMAT || index.project != project.uuid() {
            return Err(failed(
                &self.index(),
                "the undo history belongs to another version or project",
            ));
        }
        let steps = index
            .steps
            .into_iter()
            .map(|s| StoredStep {
                id: s.id,
                text: s.text,
                created: s.created,
                path: self.root.join("steps").join(&s.file),
                file: s.file,
            })
            .collect();
        let mut stack = UndoStack::from_steps(steps, index.done, index.next_id);
        let now: BTreeMap<String, String> = project
            .stored_files()?
            .into_iter()
            .map(|(path, content)| (path, hash(&content)))
            .collect();
        if now == index.files {
            return Ok((stack, None));
        }
        let mut before = ProjectFiles::new();
        let paths: BTreeSet<&String> = now.keys().chain(index.files.keys()).collect();
        for path in paths {
            let old = index.files.get(path);
            if old != now.get(path) {
                let content = old.map(|hash| self.fetch(hash)).transpose()?;
                before.insert(path.clone(), content);
            }
        }
        let count = before.len();
        let (text, notice) = if project.directory().is_restored_from_autosave() {
            ("Recovered unsaved changes", None)
        } else {
            (
                "Changes outside Foilfern",
                Some(format!(
                    "Another program changed {count} file(s) of the project since the last save. The change is an undo step."
                )),
            )
        };
        stack.push_done(text, vec![Operation::ReplaceFiles(before)]);
        stack.set_clean();
        Ok((stack, notice))
    }

    /// Writes the undo steps of the project, which was saved just now.
    pub(crate) fn save(&self, project: &Project, stack: &mut UndoStack) -> Result<()> {
        self.prepare()?;
        let mut files = Manifest::new();
        for (path, content) in project.stored_files()? {
            let hash = if is_large(&path) {
                hash(&content)
            } else {
                self.store(&content)?
            };
            files.insert(path, hash);
        }
        let folder = self.root.join("steps");
        let mut size = 0;
        let mut steps = Vec::new();
        let (next_id, done) = (stack.next_id(), stack.index());
        // From the newest one, so the limits drop the oldest.
        for (position, step) in stack.steps_mut().enumerate().rev() {
            let file = match step.file() {
                Some(file) => file.to_owned(),
                None => {
                    let file = format!(
                        "{}-{}.z",
                        step.id(),
                        if position < done { "undo" } else { "redo" }
                    );
                    let operations = step
                        .operations()
                        .iter()
                        .map(SavedOperation::save)
                        .collect::<Result<Vec<_>>>()?;
                    let path = folder.join(&file);
                    let content = serde_json::to_vec(&operations).map_err(|e| failed(&path, e))?;
                    compress(&path, &content)?;
                    step.set_file(file.clone());
                    file
                }
            };
            size += std::fs::metadata(folder.join(&file)).map_or(0, |m| m.len());
            if steps.len() == MAX_STEPS || (size > MAX_STEP_BYTES && !steps.is_empty()) {
                break;
            }
            steps.push(IndexStep {
                id: step.id(),
                text: step.text().to_owned(),
                created: step.created(),
                file,
            });
        }
        steps.reverse();
        let forgotten = stack.history().len() - steps.len();
        let index = Index {
            format: FORMAT,
            project: project.uuid(),
            next_id,
            done: done.saturating_sub(forgotten),
            steps,
            files,
        };
        write_json(&self.index(), &index)?;
        self.clean_up(Some(&index));
        Ok(())
    }

    /// Removes contents nothing refers to. A leftover does no harm, so
    /// errors are only logged.
    fn clean_up(&self, index: Option<&Index>) {
        let result = (|| -> Result<()> {
            let stored;
            let index = match index {
                Some(index) => Some(index),
                None => {
                    stored = read_json::<Index>(&self.index())?;
                    stored.as_ref()
                }
            };
            let mut objects: BTreeSet<String> = BTreeSet::new();
            let mut steps: BTreeSet<&str> = BTreeSet::new();
            if let Some(index) = index {
                objects.extend(index.files.values().cloned());
                steps.extend(index.steps.iter().map(|s| s.file.as_str()));
            }
            for checkpoint in self.checkpoints()? {
                objects.extend(checkpoint.files.into_values());
            }
            let entries = |path: &Path| {
                std::fs::read_dir(path)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .collect::<Vec<_>>()
            };
            for entry in entries(&self.root.join("steps")) {
                if !entry
                    .file_name()
                    .to_str()
                    .is_some_and(|n| steps.contains(n))
                {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
            for folder in entries(&self.root.join("objects")) {
                for entry in entries(&folder.path()) {
                    let hash = format!(
                        "{}{}",
                        folder.file_name().to_string_lossy(),
                        entry.file_name().to_string_lossy()
                    );
                    if !objects.contains(&hash) {
                        let _ = std::fs::remove_file(entry.path());
                    }
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            log::warn!("Cannot clean up the project history: {error}");
        }
    }

    /// The checkpoints, oldest first.
    pub fn checkpoints(&self) -> Result<Vec<Checkpoint>> {
        let folder = self.root.join("checkpoints");
        let mut out: Vec<Checkpoint> = Vec::new();
        for entry in std::fs::read_dir(&folder).into_iter().flatten() {
            let path = entry.map_err(|e| failed(&folder, e))?.path();
            if path.extension().is_some_and(|e| e == "json")
                && let Some(checkpoint) = read_json(&path)?
            {
                out.push(checkpoint);
            }
        }
        out.sort_by(|a, b| (a.created, &a.name).cmp(&(b.created, &b.name)));
        Ok(out)
    }

    /// Keeps the current state of the project, including unsaved changes,
    /// under `name`. Fails if the name exists, unless `replace` is set.
    pub fn create_checkpoint(
        &self,
        project: &Project,
        name: &str,
        note: Option<String>,
        replace: bool,
    ) -> Result<Checkpoint> {
        check_name(name)?;
        let path = self.checkpoint(name);
        if path.exists() && !replace {
            return Err(Error::InvalidArgument(format!(
                "The checkpoint {name:?} exists. Choose another name or replace it."
            )));
        }
        self.prepare()?;
        let mut files = Manifest::new();
        for (path, content) in project.content_files()? {
            files.insert(path, self.store(&content)?);
        }
        let checkpoint = Checkpoint {
            format: FORMAT,
            project: project.uuid(),
            name: name.to_owned(),
            note,
            created: Utc::now(),
            files,
        };
        write_json(&path, &checkpoint)?;
        Ok(checkpoint)
    }

    /// Forgets a checkpoint.
    pub fn remove_checkpoint(&self, name: &str) -> Result<()> {
        self.find(name)?;
        let path = self.checkpoint(name);
        std::fs::remove_file(&path).map_err(|e| failed(&path, e))?;
        self.clean_up(None);
        Ok(())
    }

    fn find(&self, name: &str) -> Result<Checkpoint> {
        check_name(name)?;
        match read_json(&self.checkpoint(name))? {
            Some(checkpoint) => Ok(checkpoint),
            None => Err(Error::InvalidArgument(format!(
                "No checkpoint {name:?}. Checkpoints: {}.",
                self.checkpoints()?
                    .into_iter()
                    .map(|c| c.name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }

    /// The files which differ between the current state of the project and
    /// a checkpoint, with the contents of the checkpoint.
    pub fn changes_to(&self, project: &Project, name: &str) -> Result<ProjectFiles> {
        let checkpoint = self.find(name)?;
        if checkpoint.format != FORMAT {
            return Err(Error::InvalidArgument(format!(
                "The checkpoint {name:?} was written by a newer version."
            )));
        }
        let mut current = project.content_files()?;
        let mut changes = ProjectFiles::new();
        for (path, expected) in checkpoint.files {
            if current.remove(&path).is_none_or(|c| hash(&c) != expected) {
                changes.insert(path, Some(self.fetch(&expected)?));
            }
        }
        changes.extend(current.into_keys().map(|path| (path, None)));
        Ok(changes)
    }
}
