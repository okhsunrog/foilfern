//! Port of libs/librepcb/core/project/project.{h,cpp}.
//!
//! Differences to upstream: the project is a plain data tree (see
//! `docs/project-model-design.md`); all modifications go through
//! [`Project::apply()`] (in `mutation/`), the Qt signals are replaced by
//! the change journal ([`Project::changes_since()`]), and the reverse
//! relations upstream keeps as registration lists are answered by the
//! private reverse index ([`Project::is_net_signal_used()`], ...).
//! `create()` does not copy the stroke fonts of the
//! application resources yet.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use chrono::{DateTime, Utc};

use super::board::Board;
use super::change::{Change, ChangeLog, ChangesSince};
use super::circuit::{AssemblyVariant, Circuit, NetClass};
use super::error::{Error, Result};
use super::id::{BoardId, BusId, BusSegmentId, ComponentInstanceId, NetSignalId, SchematicId};
use super::library::ProjectLibrary;
use super::loader::ProjectLoader;
use super::ref_index::{ComponentUses, NetUse, RefIndex};
use super::schematic::Schematic;
use crate::application;
use crate::attribute::AttributeList;
use crate::fileio::{
    FilePath, FileSystem, TransactionalDirectory, TransactionalFileSystem, VersionFile,
};
use crate::font::StrokeFontPool;
use crate::job::OutputJobList;
use crate::serialization::{List, Mode, SExpression, SerializeObject};
use crate::types::{ElementName, FileProofName, Uuid};

/// Content of the `*.lpp` project file.
const PROJECT_FILE_CONTENT: &[u8] = b"LIBREPCB-PROJECT";

/// Contents of project files by path, `None` for a missing file (see
/// [`Project::replace_files()`]).
pub type ProjectFiles = BTreeMap<String, Option<Vec<u8>>>;

/// Directories with the native content of a project.
const CONTENT_DIRECTORIES: [&str; 6] = [
    "project",
    "circuit",
    "schematics",
    "boards",
    "library",
    "resources",
];

/// The metadata of a project (`project/metadata.lp` except the UUID).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProjectMetadata {
    /// The name.
    pub name: ElementName,
    /// The author.
    pub author: String,
    /// The version.
    pub version: FileProofName,
    /// Date/time of creation.
    pub created: DateTime<Utc>,
    /// The attributes.
    pub attributes: AttributeList,
}

/// The settings of a project (`project/settings.lp`).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProjectSettings {
    /// Locales in order of preference (for library element names).
    pub locale_order: Vec<String>,
    /// Norms in order of preference (for symbol variants).
    pub norm_order: Vec<String>,
    /// Attribute keys of custom BOM columns.
    pub custom_bom_attributes: Vec<String>,
    /// Default for
    /// [`ComponentInstance::lock_assembly()`](super::circuit::ComponentInstance::lock_assembly)
    /// of new components.
    pub default_lock_component_assembly: bool,
}

/// A LibrePCB project: metadata, settings, project library, circuit,
/// schematics and boards, backed by a transactional project directory.
#[derive(Debug)]
pub struct Project {
    pub(crate) directory: TransactionalDirectory,
    pub(crate) file_name: String,
    /// Logical source path for attribute expansion in detached snapshots only.
    /// Filesystem access always uses the separate transactional directory.
    attribute_source_paths: Option<(FilePath, FilePath)>,
    pub(crate) uuid: Uuid,
    pub(crate) metadata: ProjectMetadata,
    pub(crate) settings: ProjectSettings,
    /// Date/time of the last open or save.
    pub(crate) date_time: DateTime<Utc>,
    /// Content of `project/jobs.lp`.
    pub(crate) output_jobs: OutputJobList,
    pub(crate) stroke_fonts: StrokeFontPool,
    pub(crate) library: ProjectLibrary,
    pub(crate) circuit: Circuit,
    pub(crate) erc_approvals: BTreeSet<SExpression>,
    /// In page order.
    pub(crate) schematics: Vec<Schematic>,
    /// The first one is the primary board.
    pub(crate) boards: Vec<Board>,
    pub(crate) refs: RefIndex,
    pub(crate) journal: ChangeLog,
    pending_changes: Option<Vec<Change>>,
}

static_assertions::assert_impl_all!(Project: Send, Sync);

struct EditSavepoint<'a> {
    project: &'a mut Project,
    outer: bool,
    finished: bool,
}

impl Drop for EditSavepoint<'_> {
    fn drop(&mut self) {
        if !self.finished {
            // A panic bypasses the caller's inverse application.
            self.project.invalidate_change_journal();
        }
        if self.outer
            && let Some(pending) = self.project.pending_changes.take()
        {
            for change in pending {
                self.project.journal.push(change);
            }
        }
    }
}

/// Read-only context for item computations which need the project library
/// and the circuit (items have no back-pointers, e.g.
/// [`SchematicSymbol::pins()`](super::schematic::SchematicSymbol::pins)).
#[derive(Debug, Clone, Copy)]
pub struct ProjectView<'a> {
    /// The project library.
    pub library: &'a ProjectLibrary,
    /// The circuit.
    pub circuit: &'a Circuit,
}

impl Project {
    /// Creates a default initialized project in `directory` (upstream
    /// constructor): name "Unnamed", version "v1", no content.
    ///
    /// Fails if `file_name` does not end with `.lpp`.
    pub fn new(
        mut directory: TransactionalDirectory,
        file_name: impl Into<String>,
        uuid: Uuid,
    ) -> Result<Self> {
        let file_name = file_name.into();
        if !file_name.ends_with(".lpp") {
            return Err(Error::InvalidProjectFileSuffix);
        }
        let fonts_dir = "resources/fontobene";
        let mut fonts = Vec::new();
        for name in directory.files(fonts_dir) {
            fonts.push((
                name.clone(),
                directory.read(&format!("{fonts_dir}/{name}"))?,
            ));
        }
        let library = ProjectLibrary::new(directory.subdir("library"));
        // Second precision, like the file format.
        let now = chrono::SubsecRound::trunc_subsecs(Utc::now(), 0);
        Ok(Self {
            directory,
            file_name,
            attribute_source_paths: None,
            uuid,
            metadata: ProjectMetadata {
                name: ElementName::new("Unnamed")?,
                author: String::new(),
                version: FileProofName::new("v1")?,
                created: now,
                attributes: AttributeList::new(),
            },
            settings: ProjectSettings::default(),
            date_time: now,
            output_jobs: OutputJobList::new(),
            stroke_fonts: StrokeFontPool::from_files(fonts),
            library,
            circuit: Circuit::new(),
            erc_approvals: BTreeSet::new(),
            schematics: Vec::new(),
            boards: Vec::new(),
            refs: RefIndex::default(),
            journal: ChangeLog::default(),
            pending_changes: None,
        })
    }

    /// Creates a new project with the default assembly variant "Std" and
    /// the net class "default" (upstream static `create()`).
    ///
    /// Fails if `directory` already contains a project.
    pub fn create(
        directory: TransactionalDirectory,
        file_name: impl Into<String>,
        mut create_uuid: impl FnMut() -> Uuid,
    ) -> Result<Self> {
        let file_name = file_name.into();
        if directory.file_exists(".librepcb-project") || directory.file_exists(&file_name) {
            return Err(Error::ProjectDirectoryNotEmpty(directory.abs_path("")));
        }
        let mut project = Self::new(directory, file_name, create_uuid())?;
        project.add_assembly_variant(
            AssemblyVariant::new(
                create_uuid(),
                FileProofName::new("Std")?,
                "Standard assembly",
            ),
            None,
        )?;
        project.add_net_class(NetClass::new(create_uuid(), ElementName::new("default")?))?;
        project.journal.reset();
        Ok(project)
    }

    /// Returns the file name of the project file (`*.lpp`, without path).
    pub fn file_name(&self) -> &str {
        &self.file_name
    }

    /// Returns the absolute path of the project file, if the directory is
    /// on disk.
    pub fn file_path(&self) -> Option<FilePath> {
        self.directory.abs_path(&self.file_name)
    }

    /// Resolves path-dependent text attributes using the original project
    /// location in a snapshot, without redirecting any filesystem operations.
    pub(crate) fn attribute_file_path(&self) -> Option<FilePath> {
        self.attribute_source_paths
            .as_ref()
            .map(|(file, _)| file.clone())
            .or_else(|| self.file_path())
    }

    /// Directory counterpart of attribute_file_path; normal projects retain
    /// their existing root-directory semantics even for nested file names.
    pub(crate) fn attribute_directory_path(&self) -> Option<FilePath> {
        self.attribute_source_paths
            .as_ref()
            .map(|(_, directory)| directory.clone())
            .or_else(|| self.path())
    }

    /// Returns the absolute path of the project directory, if on disk.
    pub fn path(&self) -> Option<FilePath> {
        self.directory.abs_path("")
    }

    /// Returns the project directory.
    pub fn directory(&self) -> &TransactionalDirectory {
        &self.directory
    }

    /// Returns the UUID.
    pub fn uuid(&self) -> Uuid {
        self.uuid
    }

    /// Returns the metadata.
    pub fn metadata(&self) -> &ProjectMetadata {
        &self.metadata
    }

    /// Returns the settings.
    pub fn settings(&self) -> &ProjectSettings {
        &self.settings
    }

    /// Returns the date/time of the last open or save.
    pub fn date_time(&self) -> DateTime<Utc> {
        self.date_time
    }

    /// Returns the output jobs (upstream `getOutputJobs()`); modified with
    /// [`Mutation::SetOutputJobs`](super::Mutation::SetOutputJobs).
    pub fn output_jobs(&self) -> &OutputJobList {
        &self.output_jobs
    }

    /// Returns the stroke fonts of the project.
    pub fn stroke_fonts(&self) -> &StrokeFontPool {
        &self.stroke_fonts
    }

    /// Returns the project library.
    pub fn library(&self) -> &ProjectLibrary {
        &self.library
    }

    /// Returns the circuit.
    pub fn circuit(&self) -> &Circuit {
        &self.circuit
    }

    /// Returns the ERC message approvals.
    pub fn erc_approvals(&self) -> &BTreeSet<SExpression> {
        &self.erc_approvals
    }

    /// Returns the schematics in page order.
    pub fn schematics(&self) -> &[Schematic] {
        &self.schematics
    }

    /// Returns the schematics with their identifiers, in page order.
    pub fn schematics_with_ids(&self) -> impl Iterator<Item = (SchematicId, &Schematic)> {
        self.schematics.iter().map(|s| (s.id(), s))
    }

    /// Returns the page index of a schematic.
    pub fn schematic_index(&self, id: SchematicId) -> Option<usize> {
        self.schematics.iter().position(|s| s.uuid == id.0)
    }

    /// Returns the schematic with the given identifier.
    pub fn schematic(&self, id: SchematicId) -> Option<&Schematic> {
        self.schematics.iter().find(|s| s.uuid == id.0)
    }

    /// Returns the schematic with the given name.
    pub fn schematic_by_name(&self, name: &str) -> Option<&Schematic> {
        self.schematics.iter().find(|s| s.name().as_str() == name)
    }

    /// Returns the boards; the first one is the primary board.
    pub fn boards(&self) -> &[Board] {
        &self.boards
    }

    /// Returns the boards with their identifiers.
    pub fn boards_with_ids(&self) -> impl Iterator<Item = (BoardId, &Board)> {
        self.boards.iter().map(|b| (b.id(), b))
    }

    /// Returns the index of a board.
    pub fn board_index(&self, id: BoardId) -> Option<usize> {
        self.boards.iter().position(|b| b.uuid == id.0)
    }

    /// Returns the board with the given identifier.
    pub fn board(&self, id: BoardId) -> Option<&Board> {
        self.boards.iter().find(|b| b.uuid == id.0)
    }

    /// Returns the board with the given name.
    pub fn board_by_name(&self, name: &str) -> Option<&Board> {
        self.boards.iter().find(|b| b.name().as_str() == name)
    }

    /// Returns the primary board (the first one), if any.
    pub fn primary_board(&self) -> Option<&Board> {
        self.boards.first()
    }

    // --- Reverse index queries ---

    /// Returns all uses of a net signal.
    pub fn net_signal_uses(&self, id: NetSignalId) -> impl Iterator<Item = &NetUse> {
        self.refs.net_uses(id)
    }

    /// Whether a net signal is referenced by component signals, segments
    /// or planes (upstream `NetSignal::isUsed()`).
    pub fn is_net_signal_used(&self, id: NetSignalId) -> bool {
        self.refs.is_net_used(id)
    }

    /// Returns the net signal with the most uses (upstream
    /// `getNetSignalWithMostElements()`); ties are resolved by UUID order.
    pub fn net_signal_with_most_elements(&self) -> Option<NetSignalId> {
        self.circuit
            .net_signals
            .keys()
            .max_by_key(|id| (self.refs.net_use_count(**id), std::cmp::Reverse(**id)))
            .copied()
    }

    /// Returns the bus segments of a bus (upstream
    /// `Bus::getSchematicBusSegments()`).
    pub fn bus_uses(&self, id: BusId) -> impl Iterator<Item = &(SchematicId, BusSegmentId)> {
        self.refs.bus_uses(id)
    }

    /// Returns the symbols and devices of a component instance.
    pub fn component_uses(&self, id: ComponentInstanceId) -> Option<&ComponentUses> {
        self.refs.component_uses(id)
    }

    /// Whether a component instance has symbols or devices (upstream
    /// `ComponentInstance::isUsed()`).
    pub fn is_component_used(&self, id: ComponentInstanceId) -> bool {
        self.refs.component_uses(id).is_some_and(|u| u.count() > 0)
    }

    /// Rebuilds the reverse index from scratch and compares it with the
    /// incrementally maintained one (consistency check for tests and debug
    /// assertions; linear in the project size).
    pub fn is_ref_index_consistent(&self) -> bool {
        RefIndex::build(self) == self.refs
            && self
                .schematics
                .iter()
                .all(|s| s.is_anchor_index_consistent(self.view()))
            && self
                .boards
                .iter()
                .all(|b| b.is_pad_index_consistent(&self.library))
    }

    /// Returns the read-only context for item computations.
    pub fn view(&self) -> ProjectView<'_> {
        ProjectView {
            library: &self.library,
            circuit: &self.circuit,
        }
    }

    // --- Change notification ---

    /// Returns the revision: the sequence number of the last change (0
    /// right after opening).
    pub fn revision(&self) -> u64 {
        self.journal.revision()
    }

    /// Returns the changes after `revision`, oldest first, or
    /// [`ChangesSince::Resync`] if the journal no longer holds them.
    pub fn changes_since(&self, revision: u64) -> ChangesSince<'_> {
        self.journal.changes_since(revision)
    }

    /// Whether a calculation's model inputs are unchanged. Derived board data
    /// can be rebuilt by another worker without invalidating those inputs.
    /// An expired journal cursor fails closed, just like an actual model edit.
    pub(crate) fn only_derived_changes_since(&self, revision: u64) -> bool {
        revision <= self.revision()
            && matches!(self.changes_since(revision), ChangesSince::Changes(changes)
                if changes.iter().all(|change| matches!(change,
                    Change::Board { change: super::BoardChange::AirWires(_)
                        | super::BoardChange::PlaneFragments(_), .. })))
    }

    pub(crate) fn record(&mut self, change: Change) {
        if let Some(pending) = &mut self.pending_changes {
            pending.push(change);
        } else {
            self.journal.push(change);
        }
    }

    /// Buffers changes for a synchronous edit with exclusive project access.
    /// The caller must reverse model edits before returning an error and
    /// hold exclusive access to the file overlay for the scope. A
    /// successful rollback also restores the exact file overlay at entry.
    /// Nested scopes publish through the outermost scope on success.
    pub fn with_edit_savepoint<T, E>(
        &mut self,
        edit: impl FnOnce(&mut Self) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        let files = self.directory.file_system().snapshot_overlay();
        let revision = self.revision();
        let outer = self.pending_changes.is_none();
        let start = self.pending_changes.get_or_insert_with(Vec::new).len();
        let mut scope = EditSavepoint {
            project: self,
            outer,
            finished: false,
        };
        let result = edit(scope.project);
        if result.is_err() && scope.project.revision() == revision {
            scope.project.directory.file_system().restore_overlay(files);
            if let Some(pending) = &mut scope.project.pending_changes {
                pending.truncate(start);
            }
        }
        scope.finished = true;
        result
    }

    /// Forces observers to rebuild after an incomplete model rollback.
    pub fn invalidate_change_journal(&mut self) {
        self.journal.invalidate();
    }

    /// Replaces an asset in the transactional overlay, returning its old bytes.
    pub fn replace_asset(&mut self, path: &str, content: Option<&[u8]>) -> Result<Option<Vec<u8>>> {
        let fs = self.directory.file_system();
        let full =
            TransactionalFileSystem::clean_path(&format!("{}/{path}", self.directory.path()));
        let old = fs.read_if_exists(&full)?;
        if old.as_deref() != content {
            match content {
                Some(data) => fs.write(&full, data)?,
                None => fs.remove_file(&full)?,
            }
            self.record(Change::ProjectAsset);
        }
        Ok(old)
    }

    /// The native files of the current state, including unsaved changes, by
    /// path. User settings (`*.user.lp`), outputs and files of other
    /// programs are not part of a project's content.
    pub fn content_files(&self) -> Result<BTreeMap<String, Vec<u8>>> {
        let fs = Arc::clone(self.directory.file_system());
        let overlay = fs.snapshot_overlay();
        let mut directory = TransactionalDirectory::new(Arc::clone(&fs), self.directory.path());
        let result = self
            .write_to(&mut directory)
            .and_then(|()| self.read_content(&directory));
        fs.restore_overlay(overlay);
        result
    }

    /// Like [`Self::content_files()`], but as last read or saved.
    pub fn stored_files(&self) -> Result<BTreeMap<String, Vec<u8>>> {
        self.read_content(&self.directory)
    }

    fn read_content(
        &self,
        directory: &TransactionalDirectory,
    ) -> Result<BTreeMap<String, Vec<u8>>> {
        let mut files = BTreeMap::new();
        for path in [".librepcb-project", self.file_name.as_str()] {
            files.insert(path.to_owned(), directory.read(path)?);
        }
        let mut pending = CONTENT_DIRECTORIES.map(str::to_owned).to_vec();
        while let Some(folder) = pending.pop() {
            for name in directory.files(&folder) {
                if !name.ends_with(".user.lp") {
                    let path = format!("{folder}/{name}");
                    let content = directory.read(&path)?;
                    files.insert(path, content);
                }
            }
            for name in directory.dirs(&folder) {
                pending.push(format!("{folder}/{name}"));
            }
        }
        Ok(files)
    }

    /// Replaces (`Some`) or removes (`None`) native project files and reads
    /// the whole model from them again, e.g. for a checkpoint. Unsaved
    /// changes are written into the transactional file system first, so the
    /// returned previous contents describe the project as it was: replacing
    /// them again restores it. Paths are relative to the project directory.
    ///
    /// The revision continues and all consumers resync. On error nothing
    /// changed.
    pub fn replace_files(&mut self, files: ProjectFiles) -> Result<ProjectFiles> {
        let fs = Arc::clone(self.directory.file_system());
        let overlay = fs.snapshot_overlay();
        let result = self.reload_with(files);
        if result.is_err() {
            fs.restore_overlay(overlay);
        }
        result
    }

    fn reload_with(&mut self, files: ProjectFiles) -> Result<ProjectFiles> {
        let mut directory = TransactionalDirectory::new(
            Arc::clone(self.directory.file_system()),
            self.directory.path(),
        );
        self.write_to(&mut directory)?;
        let mut old = ProjectFiles::new();
        for (path, content) in files {
            let previous = directory.read_if_exists(&path)?;
            match &content {
                Some(data) => directory.write(&path, data)?,
                None if previous.is_some() => directory.remove_file(&path)?,
                None => {}
            }
            old.insert(path, previous);
        }
        let mut loaded = ProjectLoader::new().open(directory, &self.file_name)?;
        if loaded.uuid != self.uuid {
            return Err(Error::DifferentProject(loaded.uuid));
        }
        loaded.attribute_source_paths = self.attribute_source_paths.take();
        loaded.journal = std::mem::take(&mut self.journal);
        loaded.pending_changes = self.pending_changes.take();
        *self = loaded;
        self.record(Change::Reloaded);
        Ok(old)
    }

    // --- Saving ---

    /// Writes all project files into the transactional file system
    /// (upstream `Project::save()`); call
    /// [`TransactionalFileSystem::save()`](crate::fileio::TransactionalFileSystem::save)
    /// afterwards to commit them to disk.
    pub fn save(&mut self) -> Result<()> {
        let mut directory = TransactionalDirectory::new(
            Arc::clone(self.directory.file_system()),
            self.directory.path(),
        );
        self.write_to(&mut directory)?;
        self.date_time = Utc::now();
        Ok(())
    }

    /// Copies the current, including unsaved, project into an independent
    /// in-memory file system. Embedded libraries and assets are copied from
    /// the transactional directory, then the current model is serialized
    /// using the native save format and loaded into a fresh project.
    ///
    /// The source's files, revision, journal and last-save time are untouched.
    /// The returned project's journal starts at revision zero; derived data
    /// such as plane fragments and air wires is rebuilt by its consumer.
    /// No directory or lock is created on disk, and saving the snapshot only
    /// stages files in its own read-only transactional file system.
    pub fn snapshot(&self) -> Result<Self> {
        let mut directory = TransactionalDirectory::new_temporary()?;
        self.directory.copy_to(&mut directory)?;
        self.write_to(&mut directory)?;
        let mut snapshot = ProjectLoader::new().open(directory, &self.file_name)?;
        // Board text can expand DATE/TIME and absolute project paths. Reloading
        // must not change that geometry merely because the storage is detached.
        snapshot.date_time = self.date_time;
        snapshot.attribute_source_paths = self
            .attribute_file_path()
            .zip(self.attribute_directory_path());
        Ok(snapshot)
    }

    /// Writes the current native model into an explicitly selected directory
    /// without changing this project or its save bookkeeping. Library files
    /// and assets are maintained in the transactional directory by their
    /// editing operations and must already exist in the destination.
    fn write_to(&self, dir: &mut TransactionalDirectory) -> Result<()> {
        dir.write(
            ".librepcb-project",
            &VersionFile::new(application::file_format_version()).to_bytes(),
        )?;
        dir.write(&self.file_name, PROJECT_FILE_CONTENT)?;
        {
            let mut root = List::new("librepcb_project_metadata");
            root.append_value(&self.uuid);
            root.ensure_line_break();
            root.append_child("name", &self.metadata.name);
            root.ensure_line_break();
            root.append_child("author", &self.metadata.author);
            root.ensure_line_break();
            root.append_child("version", &self.metadata.version);
            root.ensure_line_break();
            root.append_child("created", &self.metadata.created);
            root.ensure_line_break();
            self.metadata.attributes.serialize(&mut root);
            root.ensure_line_break();
            dir.write("project/metadata.lp", &to_bytes(root)?)?;
        }
        {
            let mut root = List::new("librepcb_project_settings");
            root.ensure_line_break();
            {
                let node = root.append_list("library_locale_order");
                for locale in &self.settings.locale_order {
                    node.ensure_line_break();
                    node.append_child("locale", locale);
                }
                node.ensure_line_break();
            }
            root.ensure_line_break();
            {
                let node = root.append_list("library_norm_order");
                for norm in &self.settings.norm_order {
                    node.ensure_line_break();
                    node.append_child("norm", norm);
                }
                node.ensure_line_break();
            }
            root.ensure_line_break();
            {
                let node = root.append_list("custom_bom_attributes");
                for key in &self.settings.custom_bom_attributes {
                    node.ensure_line_break();
                    node.append_child("attribute", key);
                }
                node.ensure_line_break();
            }
            root.ensure_line_break();
            root.append_child(
                "default_lock_component_assembly",
                &self.settings.default_lock_component_assembly,
            );
            root.ensure_line_break();
            dir.write("project/settings.lp", &to_bytes(root)?)?;
        }
        {
            let mut root = List::new("librepcb_project_user_settings");
            root.ensure_line_break();
            dir.write("project/settings.user.lp", &to_bytes(root)?)?;
        }
        {
            let mut root = List::new("librepcb_jobs");
            self.output_jobs.serialize(&mut root);
            dir.write("project/jobs.lp", &to_bytes(root)?)?;
        }
        {
            let mut root = List::new("librepcb_circuit");
            self.circuit.serialize(&mut root);
            dir.write("circuit/circuit.lp", &to_bytes(root)?)?;
        }
        {
            let mut root = List::new("librepcb_erc");
            for node in &self.erc_approvals {
                root.ensure_line_break();
                root.push(node.clone());
            }
            root.ensure_line_break();
            dir.write("circuit/erc.lp", &to_bytes(root)?)?;
        }
        {
            let mut root = List::new("librepcb_schematics");
            for schematic in &self.schematics {
                root.ensure_line_break();
                let path = format!("schematics/{}", schematic.directory_name());
                root.append_child("schematic", &format!("{path}/schematic.lp"));
                schematic.save(&mut dir.subdir(&path))?;
            }
            root.ensure_line_break();
            dir.write("schematics/schematics.lp", &to_bytes(root)?)?;
        }
        {
            let mut root = List::new("librepcb_boards");
            for board in &self.boards {
                root.ensure_line_break();
                let path = format!("boards/{}", board.directory_name());
                root.append_child("board", &format!("{path}/board.lp"));
                board.save(&mut dir.subdir(&path))?;
            }
            root.ensure_line_break();
            dir.write("boards/boards.lp", &to_bytes(root)?)?;
        }
        Ok(())
    }

    /// Whether `dir` contains a project (upstream `isProjectDirectory()`).
    pub fn is_project_directory(dir: &FilePath) -> bool {
        dir.path_to(".librepcb-project").is_existing_file()
    }

    /// Whether `file` is a project file in a project directory (upstream
    /// `isProjectFile()`).
    pub fn is_project_file(file: &FilePath) -> bool {
        file.suffix() == "lpp"
            && file.is_existing_file()
            && file
                .parent_dir()
                .is_some_and(|d| Self::is_project_directory(&d))
    }

    /// Whether `path` is located inside a project directory (upstream
    /// `isFilePathInsideProjectDirectory()`).
    pub fn is_file_path_inside_project_directory(path: &FilePath) -> bool {
        let mut parent = path.parent_dir();
        while let Some(dir) = parent {
            if Self::is_project_directory(&dir) {
                return true;
            }
            if dir.is_root() {
                return false;
            }
            parent = dir.parent_dir();
        }
        false
    }
}

fn to_bytes(root: List) -> crate::serialization::Result<Vec<u8>> {
    SExpression::from(root).to_byte_array(Mode::LibrePcb)
}
