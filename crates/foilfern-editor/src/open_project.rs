//! A project opened for editing from disk: the [`ProjectEditor`] plus the
//! locked file system of the project directory and the save state
//! (upstream: the part of `ProjectEditor`/`ControlPanel::openProject()`
//! which opens and locks a project; no direct counterpart).
//!
//! The application and the MCP server share open projects as
//! [`SharedProject`] (`Arc<parking_lot::Mutex<OpenProject>>`, see
//! `docs/ui-design.md`, decision 3 and 4): whoever edits takes the lock,
//! runs one command (one undo group) and releases it; locks are never
//! held across `.await` or while waiting for another thread.

use std::sync::Arc;

use foilfern_core::fileio::{
    FilePath, FileSystem, LockHandler, LockStatus, RestoreMode, TransactionalDirectory,
    TransactionalFileSystem,
};
use foilfern_core::project::loader::MigrationLog;
use foilfern_core::project::{LibraryElementKind, Project, ProjectFiles, ProjectLoader};
use foilfern_core::types::Uuid;

use crate::history::{Checkpoint, ProjectHistory};
use crate::{Error, LibraryElementSource, Operation, ProjectEditor, Result};

/// An open project shared between threads (UI, MCP server, workers).
pub type SharedProject = Arc<parking_lot::Mutex<OpenProject>>;

/// Lock handler which overrides stale locks (left behind by a crashed
/// process) and refuses locks of running applications, so upstream
/// LibrePCB and this process never edit the same directory concurrently.
pub fn override_stale_locks(
    _dir: &FilePath,
    status: LockStatus,
    _owner: &str,
) -> foilfern_core::fileio::Result<bool> {
    Ok(status == LockStatus::StaleLock)
}

/// A project opened from disk, edited through its [`ProjectEditor`].
#[derive(Debug)]
pub struct OpenProject {
    /// The project editor (project, undo stack, library element source).
    pub editor: ProjectEditor,
    /// Session-local reviewed routing candidates; never serialized.
    pub routing: crate::routing_service::RoutingService,
    /// The latest declarative schematic proposal for this project session.
    pub design_preview: Option<crate::design_preview::DesignPreview>,
    /// The file system of the project directory; while it exists, the
    /// directory is locked (upstream compatible `.lock` file).
    pub file_system: Arc<TransactionalFileSystem>,
    /// Revision at the last save (or open).
    pub saved_revision: u64,
    /// Whether the project was modified by the loader (file format
    /// upgrade) and not saved yet.
    pub upgraded: bool,
    /// The log of the file format upgrade (if [`upgraded`](Self::upgraded)
    /// by [`open_with()`](Self::open_with)).
    pub migration_log: Option<MigrationLog>,
    /// The undo history and checkpoints on disk, `None` for a project
    /// without a writable directory.
    history: Option<ProjectHistory>,
    /// What the user should know about the undo history: another program
    /// changed the project, or it could not be read or written. The project
    /// itself is not affected.
    pub history_notice: Option<String>,
}

static_assertions::assert_impl_all!(OpenProject: Send, Sync);

impl OpenProject {
    /// Wraps a loaded or newly created project.
    pub fn new(
        project: Project,
        file_system: Arc<TransactionalFileSystem>,
        upgraded: bool,
        source: Arc<dyn LibraryElementSource>,
    ) -> Self {
        let history = project
            .path()
            .filter(|_| file_system.is_writable())
            .map(|path| ProjectHistory::new(&path));
        Self {
            saved_revision: project.revision(),
            editor: ProjectEditor::with_source(project, source),
            routing: Default::default(),
            design_preview: None,
            file_system,
            upgraded,
            migration_log: None,
            history,
            history_notice: None,
        }
    }

    /// Opens the project file `file_name` in the directory `dir`: locks
    /// the directory (stale locks are overridden, locks of running
    /// applications refused) and loads the project, upgrading older file
    /// formats in memory ([`upgraded`](Self::upgraded)).
    pub fn open(
        dir: &FilePath,
        file_name: &str,
        source: Arc<dyn LibraryElementSource>,
    ) -> Result<Self> {
        let mut handler = override_stale_locks;
        Self::open_with(dir, file_name, source, RestoreMode::No, Some(&mut handler))
    }

    /// Opens the saved state of a project to look at it, also while another
    /// process works on it. No lock is taken and nothing can be saved.
    pub fn open_read_only(
        dir: &FilePath,
        file_name: &str,
        source: Arc<dyn LibraryElementSource>,
    ) -> Result<Self> {
        let fs = Arc::new(TransactionalFileSystem::open_ro(dir)?);
        let mut loader = ProjectLoader::new();
        let project = loader.open(TransactionalDirectory::new(Arc::clone(&fs), ""), file_name)?;
        let migration_log = loader.migration_log().cloned();
        let mut open = Self::new(project, fs, migration_log.is_some(), source);
        open.migration_log = migration_log;
        Ok(open)
    }

    /// Like [`open()`](Self::open), with the decisions about an autosave
    /// backup (`restore`) and an existing directory lock (`lock_handler`)
    /// left to the caller (upstream `GuiApplication::openProject()` asks
    /// the user). The file format migration log is kept in
    /// [`migration_log`](Self::migration_log).
    pub fn open_with(
        dir: &FilePath,
        file_name: &str,
        source: Arc<dyn LibraryElementSource>,
        restore: RestoreMode<'_>,
        lock_handler: Option<LockHandler<'_>>,
    ) -> Result<Self> {
        let fs = Arc::new(TransactionalFileSystem::open(
            dir,
            true,
            restore,
            lock_handler,
        )?);
        let mut loader = ProjectLoader::new();
        let project = loader.open(TransactionalDirectory::new(Arc::clone(&fs), ""), file_name)?;
        let migration_log = loader.migration_log().cloned();
        let mut open = Self::new(project, fs, migration_log.is_some(), source);
        open.migration_log = migration_log;
        open.load_history();
        Ok(open)
    }

    /// Continues the undo history of the last session. A project opens
    /// without it if it cannot be read.
    fn load_history(&mut self) {
        let Some(history) = &self.history else {
            return;
        };
        match history.load(self.editor.project()) {
            Ok((stack, notice)) => {
                self.editor.set_undo_stack(stack);
                self.history_notice = notice;
            }
            Err(error) => {
                log::warn!("The undo history is not available: {error}");
                self.history_notice = Some(format!(
                    "The undo steps of earlier sessions are not available. {error}"
                ));
            }
        }
    }

    fn checkpoint_store(&self) -> Result<&ProjectHistory> {
        self.history
            .as_ref()
            .ok_or_else(|| Error::History("the project directory is not writable".into()))
    }

    /// The named states of the project, oldest first.
    pub fn checkpoints(&self) -> Result<Vec<Checkpoint>> {
        self.history
            .as_ref()
            .map_or_else(|| Ok(Vec::new()), ProjectHistory::checkpoints)
    }

    /// Keeps the current state, including unsaved changes, under a name.
    /// It is on disk at once and does not need a save.
    pub fn create_checkpoint(
        &mut self,
        name: &str,
        note: Option<String>,
        replace: bool,
    ) -> Result<Checkpoint> {
        if self.editor.undo_stack().is_group_active() {
            return Err(Error::GroupActive);
        }
        self.checkpoint_store()?
            .create_checkpoint(self.project(), name, note, replace)
    }

    /// Returns to a checkpoint as one undo step with the text `text`.
    /// Returns how many files changed; without any there is no step.
    pub fn restore_checkpoint(&mut self, name: &str, text: impl Into<String>) -> Result<usize> {
        let changes = self.checkpoint_store()?.changes_to(self.project(), name)?;
        let count = changes.len();
        if count > 0 {
            self.editor.execute_atomic(text, |tx| {
                tx.apply_operation(Operation::ReplaceFiles(changes))
            })?;
        }
        Ok(count)
    }

    /// Forgets a checkpoint.
    pub fn remove_checkpoint(&mut self, name: &str) -> Result<()> {
        self.checkpoint_store()?.remove_checkpoint(name)
    }

    /// Replaces elements of the project library by the version in the given
    /// directories, as one undo step with the text `text`. This is upstream's
    /// project library updater for single elements of an open project.
    /// Returns how many files changed; without any there is no step. If the
    /// project does not load with the new elements, nothing changes.
    pub fn update_library_elements(
        &mut self,
        elements: &[(LibraryElementKind, Uuid, FilePath)],
        text: impl Into<String>,
    ) -> Result<usize> {
        let mut files = ProjectFiles::new();
        for (kind, uuid, source) in elements {
            let (kind, uuid) = (*kind, *uuid);
            if !self.project().library().contains(kind, &uuid) {
                return Err(Error::NotInProjectLibrary { kind, uuid });
            }
            let source = TransactionalFileSystem::open_ro(source)?;
            let directory = self.project().directory();
            let folder = format!("library/{}/{uuid}", kind.directory_name());
            for name in directory.files(&folder) {
                files.insert(format!("{folder}/{name}"), None);
            }
            for name in source.files("") {
                files.insert(format!("{folder}/{name}"), Some(source.read(&name)?));
            }
        }
        let directory = self.project().directory();
        let mut changes = ProjectFiles::new();
        for (path, content) in files {
            if directory.read_if_exists(&path)? != content {
                changes.insert(path, content);
            }
        }
        let count = changes.len();
        if count > 0 {
            self.editor.execute_atomic(text, |tx| {
                tx.apply_operation(Operation::ReplaceFiles(changes))
            })?;
        }
        Ok(count)
    }

    /// Moves the project behind a shared mutex.
    pub fn into_shared(self) -> SharedProject {
        Arc::new(parking_lot::Mutex::new(self))
    }

    /// Returns the project.
    pub fn project(&self) -> &Project {
        self.editor.project()
    }

    /// Whether there are changes which are not saved to disk yet: the undo
    /// stack is not in its clean (saved) state, or the file format was
    /// upgraded. Derived data (air wires, plane fragments) is not saved
    /// and does not count.
    pub fn has_unsaved_changes(&self) -> bool {
        self.upgraded || !self.editor.is_clean()
    }

    /// Returns the path of the project file (`*.lpp`).
    pub fn file_path(&self) -> String {
        self.project()
            .file_path()
            .map(|p| p.to_native())
            .unwrap_or_default()
    }

    /// Writes all project files and commits them to disk, then the undo
    /// history. If only the latter fails, the project is saved and
    /// [`history_notice`](Self::history_notice) says so.
    pub fn save(&mut self) -> Result<()> {
        self.editor.save()?;
        self.saved_revision = self.project().revision();
        self.upgraded = false;
        self.migration_log = None;
        self.history_notice = None;
        if let Some(history) = &self.history
            && let Err(error) = self.editor.save_history(history)
        {
            log::warn!("Cannot save the undo history: {error}");
            self.history_notice = Some(format!(
                "The project is saved, but not its undo history. {error}"
            ));
        }
        Ok(())
    }
}
