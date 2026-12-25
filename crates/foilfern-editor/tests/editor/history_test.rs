//! The undo history and checkpoints of a project on disk.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use foilfern_core::fileio::{FilePath, TransactionalDirectory, TransactionalFileSystem};
use foilfern_core::project::ChangesSince;
use foilfern_core::types::{Angle, CircuitIdentifier, ElementName};
use foilfern_editor::commands::*;
use foilfern_editor::{OpenProject, create_project};

use crate::helpers::{lib, library_source, mm, run_cli, snapshot};

type Files = BTreeMap<String, Vec<u8>>;

/// The native files, without the history and user settings.
fn files(dir: &Path) -> Files {
    let mut files = snapshot(dir);
    files.retain(|path, _| !path.starts_with(".foilfern/") && !path.ends_with(".user.lp"));
    files
}

fn create(dir: &Path) -> OpenProject {
    let fs = Arc::new(TransactionalFileSystem::open_rw(&FilePath::new(dir).unwrap()).unwrap());
    let fonts =
        FilePath::new(Path::new(env!("LIBREPCB_UPSTREAM_DIR")).join("share/librepcb/fontobene"))
            .unwrap();
    let directory = TransactionalDirectory::new(Arc::clone(&fs), "");
    let project = create_project(directory, "test.lpp", Some(&fonts)).unwrap();
    let mut open = OpenProject::new(project, fs, false, Arc::new(library_source()));
    open.save().unwrap();
    open
}

fn open(dir: &Path) -> OpenProject {
    OpenProject::open(
        &FilePath::new(dir).unwrap(),
        "test.lpp",
        Arc::new(library_source()),
    )
    .unwrap()
}

/// A page with two connected parts from the library, placed on a board.
fn draw(open: &mut OpenProject) {
    let editor = &mut open.editor;
    editor
        .execute(AddSchematic {
            name: ElementName::new("Main").unwrap(),
            index: None,
        })
        .unwrap();
    editor
        .execute(AddBoard::new(ElementName::new("default").unwrap()))
        .unwrap();
    for (name, x) in [("R1", 25.4), ("R2", 50.8)] {
        editor
            .execute(AddComponent {
                name: Some(CircuitIdentifier::new(name).unwrap()),
                device: Some(lib::r0805()),
                place: Some(SymbolPlacement {
                    schematic: None,
                    position: mm(x, 50.8),
                    rotation: Angle::DEG0,
                    mirrored: false,
                    gate_offset: None,
                }),
                ..AddComponent::new(lib::resistor())
            })
            .unwrap();
        editor
            .execute(AddDevice {
                component: name.into(),
                board: None,
                device: None,
                footprint: None,
                position: mm(x, 10.0),
                rotation: Angle::DEG90,
                mirrored: false,
            })
            .unwrap();
    }
}

fn texts(open: &OpenProject) -> Vec<(String, bool)> {
    open.editor
        .undo_stack()
        .history()
        .into_iter()
        .map(|e| (e.text, e.done))
        .collect()
}

#[test]
fn undo_and_redo_continue_after_reopening() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut project = create(dir);
    let empty = files(dir);
    draw(&mut project);
    let steps = texts(&project);
    assert_eq!(steps.len(), 6);
    // Unsaved steps are not part of the history on disk.
    project.save().unwrap();
    let drawn = files(dir);
    drop(project);

    let mut project = open(dir);
    assert_eq!(project.history_notice, None);
    assert!(!project.has_unsaved_changes());
    assert_eq!(texts(&project), steps);
    // One step at a time, each in a session of its own.
    for _ in 0..2 {
        assert!(project.editor.undo().unwrap());
        project.save().unwrap();
        drop(project);
        project = open(dir);
    }
    assert_eq!(texts(&project).iter().filter(|(_, done)| *done).count(), 4);
    while project.editor.undo().unwrap() {}
    assert!(project.has_unsaved_changes());
    project.save().unwrap();
    assert_eq!(files(dir), empty);
    drop(project);

    let mut project = open(dir);
    assert_eq!(texts(&project).iter().filter(|(_, done)| *done).count(), 0);
    while project.editor.redo().unwrap() {}
    project.save().unwrap();
    assert_eq!(files(dir), drawn);
    // A new edit after an undo drops the undone steps, also on disk.
    project.editor.undo().unwrap();
    project
        .editor
        .execute(AddSchematic {
            name: ElementName::new("Second").unwrap(),
            index: None,
        })
        .unwrap();
    project.save().unwrap();
    drop(project);
    let project = open(dir);
    assert_eq!(texts(&project).len(), 6);
    assert!(texts(&project).iter().all(|(_, done)| *done));
    let stored = std::fs::read_dir(dir.join(".foilfern/steps")).unwrap();
    assert_eq!(stored.count(), 6);
    assert_eq!(
        std::fs::read_to_string(dir.join(".foilfern/.gitignore")).unwrap(),
        "*\n"
    );
}

#[test]
fn a_change_of_another_program_becomes_a_step() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut project = create(dir);
    let empty = files(dir);
    draw(&mut project);
    project.save().unwrap();
    drop(project);
    let drawn = files(dir);

    let board = dir.join("boards/default/board.lp");
    let content = std::fs::read_to_string(&board).unwrap();
    std::fs::write(&board, content.replace("25.4 10.0", "24.4 11.0")).unwrap();
    let changed = files(dir);
    assert_ne!(changed, drawn);

    let mut project = open(dir);
    let notice = project.history_notice.clone().unwrap();
    assert!(
        notice.contains("Another program changed 1 file(s)"),
        "{notice}"
    );
    assert!(!project.has_unsaved_changes());
    assert_eq!(texts(&project).len(), 7);
    let revision = project.project().revision();
    assert!(project.editor.undo().unwrap());
    // Everything is read again, so consumers have to start over.
    assert!(project.project().revision() > revision);
    assert_eq!(
        project.project().changes_since(revision),
        ChangesSince::Resync
    );
    project.save().unwrap();
    assert_eq!(files(dir), drawn);
    drop(project);

    let mut project = open(dir);
    assert_eq!(project.history_notice, None);
    project.editor.redo().unwrap();
    project.save().unwrap();
    assert_eq!(files(dir), changed);
    while project.editor.undo().unwrap() {}
    project.save().unwrap();
    assert_eq!(files(dir), empty);
}

#[test]
fn checkpoints_keep_named_states_and_restoring_is_a_step() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut project = create(dir);
    let empty = files(dir);
    project
        .create_checkpoint("empty", Some("Nothing yet".into()), false)
        .unwrap();
    draw(&mut project);
    // The state does not have to be saved.
    project.create_checkpoint("drawn", None, false).unwrap();
    let error = project
        .create_checkpoint("drawn", None, false)
        .unwrap_err()
        .to_string();
    assert!(error.contains("exists"), "{error}");
    for name in ["", ".hidden", "a/b", "ü", "../up", " ", "end "] {
        assert!(project.create_checkpoint(name, None, true).is_err());
    }
    project.create_checkpoint("two words", None, false).unwrap();
    project.remove_checkpoint("two words").unwrap();
    project.save().unwrap();
    let drawn = files(dir);
    drop(project);

    let mut project = open(dir);
    let names: Vec<_> = project
        .checkpoints()
        .unwrap()
        .into_iter()
        .map(|c| (c.name, c.note))
        .collect();
    assert_eq!(
        names,
        [
            ("empty".to_owned(), Some("Nothing yet".to_owned())),
            ("drawn".to_owned(), None)
        ]
    );
    let error = project
        .restore_checkpoint("other", "Restore")
        .unwrap_err()
        .to_string();
    assert!(error.contains("empty, drawn"), "{error}");
    assert_eq!(project.restore_checkpoint("drawn", "Restore").unwrap(), 0);
    assert_eq!(texts(&project).len(), 6);
    assert!(
        project
            .restore_checkpoint("empty", "Restore empty")
            .unwrap()
            > 0
    );
    assert!(project.project().schematics().is_empty());
    assert_eq!(texts(&project).last().unwrap().0, "Restore empty");
    project.save().unwrap();
    assert_eq!(files(dir), empty);
    drop(project);

    // The way back works as well, step by step and by name.
    let mut project = open(dir);
    assert!(project.editor.undo().unwrap());
    project.save().unwrap();
    assert_eq!(files(dir), drawn);
    project.editor.undo().unwrap();
    project
        .restore_checkpoint("drawn", "Restore drawn")
        .unwrap();
    project.save().unwrap();
    assert_eq!(files(dir), drawn);

    let objects = || {
        snapshot(&dir.join(".foilfern/objects"))
            .into_keys()
            .collect::<Vec<_>>()
            .len()
    };
    let before = objects();
    project.remove_checkpoint("empty").unwrap();
    project.remove_checkpoint("drawn").unwrap();
    assert!(project.checkpoints().unwrap().is_empty());
    assert!(objects() < before);
    // The parts are not wired, so only opening the project has to succeed.
    if let Some((ok, output)) = run_cli(dir, &[]) {
        assert!(ok, "{output}");
    }
}

#[test]
fn a_damaged_history_does_not_affect_project_or_checkpoints() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut project = create(dir);
    draw(&mut project);
    project.create_checkpoint("drawn", None, false).unwrap();
    project.save().unwrap();
    drop(project);
    let drawn = files(dir);
    // A step that cannot be read stays; the project does not change.
    let steps = dir.join(".foilfern/steps");
    let last = snapshot(&steps).into_keys().last().unwrap();
    std::fs::write(steps.join(last), b"damaged").unwrap();
    let mut project = open(dir);
    assert!(project.editor.undo().is_err());
    assert_eq!(texts(&project).len(), 6);
    assert!(!project.has_unsaved_changes());
    drop(project);

    std::fs::write(dir.join(".foilfern/history.json"), b"{}").unwrap();
    let mut project = open(dir);
    assert!(texts(&project).is_empty());
    assert!(
        project
            .history_notice
            .as_deref()
            .unwrap()
            .contains("not available")
    );
    project
        .editor
        .execute(AddSchematic {
            name: ElementName::new("Second").unwrap(),
            index: None,
        })
        .unwrap();
    project.restore_checkpoint("drawn", "Restore").unwrap();
    project.save().unwrap();
    assert_eq!(project.history_notice, None);
    assert_eq!(files(dir), drawn);
}
