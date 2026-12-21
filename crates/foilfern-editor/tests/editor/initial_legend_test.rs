//! Initial placement uses native text/mask geometry and the ordinary undo journal.
use super::helpers::{create_project, lib, library_source, mm};
use foilfern_core::project::{BoardMutation, Mutation};
use foilfern_core::types::{Angle, ElementName};
use foilfern_editor::commands::{AddBoard, AddComponent, AddDevice, SetBoardOutline};
use foilfern_editor::legend_placement::initial::{
    self, InitialLegendStatus, PlaceInitialDeviceLegend,
};
use foilfern_editor::{Error, ProjectEditor};
use std::sync::Arc;

#[test]
fn initial_legend_respects_locks_and_cancelled_search_rolls_back() {
    let tmp = tempfile::tempdir().unwrap();
    let mut editor =
        ProjectEditor::with_source(create_project(tmp.path()), Arc::new(library_source()));
    let board = editor
        .execute(AddBoard::new(ElementName::new("Board").unwrap()))
        .unwrap()
        .board;
    editor
        .execute(SetBoardOutline::rect(Some(board), mm(0., 0.), mm(40., 30.)))
        .unwrap();
    let mut components = Vec::new();
    for x in [10., 20.] {
        let component = editor
            .execute(AddComponent {
                device: Some(lib::c0805()),
                ..AddComponent::new(lib::capacitor())
            })
            .unwrap()
            .component;
        editor
            .execute(AddDevice {
                component: component.into(),
                board: Some(board),
                device: None,
                footprint: None,
                position: mm(x, 15.),
                rotation: Angle::DEG0,
                mirrored: false,
            })
            .unwrap();
        components.push(component);
    }
    let before = editor.project().board(board).unwrap().clone();
    let revision = editor.project().revision();
    let mut checkpoints = 0;
    let error = editor
        .execute_atomic("Cancelled initial legend", |tx| {
            initial::place(tx, board, components.clone(), || {
                checkpoints += 1;
                if checkpoints == 2 {
                    Err(Error::InvalidArgument("cancelled".into()))
                } else {
                    Ok(())
                }
            })
        })
        .unwrap_err();
    assert!(error.to_string().contains("cancelled"));
    assert_eq!(editor.project().board(board).unwrap(), &before);
    assert_eq!(editor.project().revision(), revision);
    let mut locked = before.device(components[0]).unwrap().clone();
    for mut text in locked.stroke_texts().values().cloned().collect::<Vec<_>>() {
        text.set_locked(true);
        locked.insert_stroke_text(text);
    }
    editor
        .apply_mutations(
            "Lock text",
            vec![Mutation::Board(BoardMutation::UpdateDevice {
                board,
                device: locked.clone(),
            })],
        )
        .unwrap();
    let reports = editor
        .execute(PlaceInitialDeviceLegend {
            board,
            components: components.clone(),
        })
        .unwrap();
    assert_eq!(reports[0].status, InitialLegendStatus::Locked);
    assert!(!reports[0].verified_clear());
    assert_eq!(
        editor
            .project()
            .board(board)
            .unwrap()
            .device(components[0])
            .unwrap(),
        &locked
    );
    assert_eq!(reports[1].status, InitialLegendStatus::Moved);
    assert!(reports[1].verified_clear());
    let mut restored = editor
        .project()
        .board(board)
        .unwrap()
        .device(components[1])
        .unwrap()
        .clone();
    for text in before
        .device(components[1])
        .unwrap()
        .stroke_texts()
        .values()
    {
        restored.insert_stroke_text(text.clone());
    }
    assert_eq!(&restored, before.device(components[1]).unwrap());
    let revision = editor.project().revision();
    let reports = editor
        .execute(PlaceInitialDeviceLegend {
            board,
            components: vec![components[1]],
        })
        .unwrap();
    assert_eq!(reports[0].status, InitialLegendStatus::Unchanged);
    assert_eq!(reports[0].attempts, 0);
    assert_eq!(editor.project().revision(), revision);
}

#[test]
fn same_footprint_texts_avoid_each_other_and_match_separate_searches() {
    let tmp = tempfile::tempdir().unwrap();
    let mut editor =
        ProjectEditor::with_source(create_project(tmp.path()), Arc::new(library_source()));
    let board = editor
        .execute(AddBoard::new(ElementName::new("Board").unwrap()))
        .unwrap()
        .board;
    editor
        .execute(SetBoardOutline::rect(Some(board), mm(0., 0.), mm(50., 30.)))
        .unwrap();
    let mut components = Vec::new();
    // Coincident bodies force the first two names on each side to compete
    // for the same clear pose. The last text can use a pose on the other side.
    for mirrored in [false, false, true, true] {
        let component = editor
            .execute(AddComponent {
                device: Some(lib::c0805()),
                ..AddComponent::new(lib::capacitor())
            })
            .unwrap()
            .component;
        editor
            .execute(AddDevice {
                component: component.into(),
                board: Some(board),
                device: None,
                footprint: None,
                position: mm(20., 15.),
                rotation: Angle::DEG0,
                mirrored,
            })
            .unwrap();
        components.push(component);
    }
    let before = editor.project().board(board).unwrap().clone();
    let reports = editor
        .execute(PlaceInitialDeviceLegend {
            board,
            components: components.clone(),
        })
        .unwrap();
    assert_eq!(reports.len(), 4);
    for report in &reports {
        assert_eq!(report.status, InitialLegendStatus::Moved, "{report:?}");
        assert!(report.verified_clear(), "{report:?}");
    }
    let together = editor.project().board(board).unwrap().clone();
    assert!(editor.undo().unwrap());
    assert_eq!(editor.project().board(board).unwrap(), &before);
    for (component, together) in components.into_iter().zip(&reports) {
        let separate = editor
            .execute(PlaceInitialDeviceLegend {
                board,
                components: vec![component],
            })
            .unwrap();
        assert_eq!(separate[0].attempts, together.attempts);
        assert!(separate[0].verified_clear());
    }
    assert_eq!(editor.project().board(board).unwrap(), &together);
}

#[test]
fn a_moved_name_stays_nearer_its_own_part_than_a_neighbour() {
    let tmp = tempfile::tempdir().unwrap();
    let mut editor =
        ProjectEditor::with_source(create_project(tmp.path()), Arc::new(library_source()));
    let board = editor
        .execute(AddBoard::new(ElementName::new("Board").unwrap()))
        .unwrap()
        .board;
    editor
        .execute(SetBoardOutline::rect(Some(board), mm(0., 0.), mm(40., 30.)))
        .unwrap();
    // A column of capacitors: the search tries upward first, where the
    // first clear spot of a lower name lies beside the part above it.
    let mut components = Vec::new();
    for (y, rotation) in [(15., Angle::DEG0), (17.4, Angle::DEG0), (19.8, Angle::DEG0)] {
        let component = editor
            .execute(AddComponent {
                device: Some(lib::c0805()),
                ..AddComponent::new(lib::capacitor())
            })
            .unwrap()
            .component;
        editor
            .execute(AddDevice {
                component: component.into(),
                board: Some(board),
                device: None,
                footprint: None,
                position: mm(10., y),
                rotation,
                mirrored: false,
            })
            .unwrap();
        components.push(component);
    }
    let reports = editor
        .execute(PlaceInitialDeviceLegend {
            board,
            components: components.clone(),
        })
        .unwrap();
    let b = editor.project().board(board).unwrap();
    let distance = |a: foilfern_core::types::Point, b: foilfern_core::types::Point| {
        let (dx, dy) = ((a.x - b.x).to_mm(), (a.y - b.y).to_mm());
        dx * dx + dy * dy
    };
    let mut moved = 0;
    for report in reports
        .iter()
        .filter(|r| r.status == InitialLegendStatus::Moved)
    {
        moved += 1;
        let text = b.device(report.component).unwrap().stroke_texts()[&report.text].position();
        let own = distance(text, b.device(report.component).unwrap().position());
        for other in components.iter().filter(|c| **c != report.component) {
            let theirs = distance(text, b.device(*other).unwrap().position());
            assert!(
                own <= theirs + 0.01,
                "{report:?}: own {own}, other {theirs}"
            );
        }
    }
    assert!(moved > 0, "{reports:?}");
}
