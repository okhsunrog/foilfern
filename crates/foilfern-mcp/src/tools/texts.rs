//! Texts of the drawings: `board_text_edit` (silkscreen labels and other
//! board texts) and `schematic_note_edit` (page notes). Both take several
//! edits in one undo step.

use foilfern_core::geometry::Text;
use foilfern_core::project::board::{
    Board, BoardDevice, BoardItem, BoardItemKind, BoardStrokeTextData,
};
use foilfern_core::project::{
    BoardMutation, ComponentInstanceId, Mutation, Project, SchematicMutation,
};
use foilfern_core::types::{
    Alignment, Angle, HAlign, Layer, Length, PositiveLength, StrokeTextSpacing, UnsignedLength,
    Uuid, VAlign,
};
use foilfern_editor::legend_placement::LegendObstacles;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ErrorKind, ToolError, ToolResult};
use crate::outcome::ToolOutput;
use crate::resolve;
use crate::session::Session;
use crate::tools::board_edit::{BoardTextTarget, legend_json, positive, unsigned};
use crate::tools::design::{FieldAlign, legend_blocked_by, legend_designators};
use crate::tools::legend_arrange::{NAME, show_names};
use crate::tools::write::write;
use crate::units::{PointMm, angle};
use crate::views;

/// Most edits of one call. Each text is checked against the whole board.
const MAX_EDITS: usize = 256;

/// A new text on the board.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NewBoardText {
    /// The text, e.g. "3V3". Attributes like {{PROJECT}} are allowed.
    pub text: String,
    /// Position of the alignment point in board millimeters.
    pub position: PointMm,
    /// Board layer, default top_legend. Text on bottom layers is mirrored.
    pub layer: Option<String>,
    /// Text height, default 1 mm.
    #[serde(alias = "height")]
    pub height_mm: Option<f64>,
    /// Stroke width, default 0.15 mm or the board's silkscreen minimum.
    pub stroke_width_mm: Option<f64>,
    /// Absolute rotation in degrees, default 0.
    pub rotation: Option<f64>,
    /// Default centered.
    pub align: Option<FieldAlign>,
}

/// Changes of an existing text. Omitted fields stay.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BoardTextChange {
    /// Scoped target from board_legend_list; also footprint texts.
    pub target: BoardTextTarget,
    pub text: Option<String>,
    /// New position in board millimeters.
    pub position: Option<PointMm>,
    /// Absolute rotation in degrees.
    pub rotation: Option<f64>,
    #[serde(alias = "height")]
    pub height_mm: Option<f64>,
    pub stroke_width_mm: Option<f64>,
    pub align: Option<FieldAlign>,
}

/// Arguments of `board_text_edit`.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct BoardTextEditArgs {
    /// Board name, index or UUID (default: first board).
    pub board: Option<String>,
    pub add: Vec<NewBoardText>,
    pub change: Vec<BoardTextChange>,
    /// UUIDs of board texts to delete. Footprint texts belong to their part.
    pub remove: Vec<String>,
    /// Designators of parts whose names are not printed any more.
    pub hide: Vec<String>,
    /// Designators of parts which get the name of their footprint back.
    pub show: Vec<String>,
    /// Fail with `stale_revision` if the project revision differs.
    pub expected_revision: Option<u64>,
}

fn printable(text: &str) -> ToolResult<()> {
    if text.trim().is_empty() {
        return Err(ToolError::invalid("A text needs visible characters."));
    }
    Ok(())
}

fn limit(count: usize) -> ToolResult<()> {
    if (1..=MAX_EDITS).contains(&count) {
        Ok(())
    } else {
        Err(ToolError::invalid(format!(
            "Supply 1-{MAX_EDITS} texts to add, change or remove."
        )))
    }
}

/// The text of `target` with its device, if it belongs to one.
fn existing(
    project: &Project,
    board: &Board,
    target: &BoardTextTarget,
) -> ToolResult<(BoardStrokeTextData, Option<BoardDevice>)> {
    let uuid = resolve::required_uuid(&target.uuid, "board text")?;
    let device = target
        .component
        .as_deref()
        .map(|key| {
            let (component, _) = resolve::component(project, key)?;
            board
                .device(component)
                .cloned()
                .ok_or_else(|| ToolError::not_found(format!("{key} is not placed.")))
        })
        .transpose()?;
    let text = device
        .as_ref()
        .map_or(board.stroke_texts(), |d| d.stroke_texts())
        .get(&uuid)
        .cloned()
        .ok_or_else(|| {
            ToolError::not_found(format!(
                "Board text {uuid} not found. See board_legend_list."
            ))
        })?;
    if text.locked() {
        return Err(ToolError::new(
            ErrorKind::Refused,
            format!("Board text {uuid} is locked."),
        ));
    }
    Ok((text, device))
}

/// `board_text_edit`.
pub fn board_text_edit(session: &mut Session, args: BoardTextEditArgs) -> ToolResult<ToolOutput> {
    let names = args.hide.len() + args.show.len();
    limit(args.add.len() + args.change.len() + args.remove.len() + names)?;
    let project = session.project()?.project();
    let (_, id, board) = resolve::board(project, args.board.as_deref())?;
    let hidden = show_names(project, board, &args.hide, false)?;
    let shown = show_names(project, board, &args.show, true)?;
    if let Some(twice) = (args.change.iter())
        .filter_map(|change| change.target.component.as_deref())
        .find(|part| args.hide.iter().chain(&args.show).any(|own| own == part))
    {
        return Err(ToolError::invalid(format!(
            "Hide or show the name of {twice} in one call and change its texts in another."
        )));
    }
    let thinnest = *board.settings().drc_settings.min_silkscreen_width();
    let mut edited: Vec<(Uuid, Option<ComponentInstanceId>)> = Vec::new();
    let mut mutations = Vec::new();
    for new in &args.add {
        printable(&new.text)?;
        let name = new.layer.as_deref().unwrap_or("top_legend").trim();
        let layer = Layer::from_id(name)
            .filter(|layer| layer.is_board())
            .ok_or_else(|| {
                ToolError::invalid(format!(
                    "Unknown board layer {name:?}. Use a layer ID such as top_legend or bot_legend."
                ))
            })?;
        let stroke_width = match new.stroke_width_mm {
            Some(width) => unsigned(width, "stroke_width_mm")?,
            None => UnsignedLength::new(Length::new(150_000).max(thinnest))?,
        };
        let centered = Alignment::new(HAlign::Center, VAlign::Center);
        let text = BoardStrokeTextData::new(
            Uuid::new_random(),
            layer,
            new.text.as_str(),
            new.position.to_point()?,
            angle(new.rotation.unwrap_or(0.0))?,
            positive(new.height_mm.unwrap_or(1.0), "height_mm")?,
            stroke_width,
            StrokeTextSpacing::Auto,
            StrokeTextSpacing::Auto,
            new.align.map_or(centered, |align| align.apply(centered)),
            layer.is_bottom(),
            true,
            false,
        );
        edited.push((text.uuid(), None));
        mutations.push(BoardMutation::AddItem {
            board: id,
            item: BoardItem::StrokeText(text),
        });
    }
    for change in &args.change {
        let (_, target_board, _) = resolve::board(project, Some(&change.target.board))?;
        if target_board != id {
            return Err(ToolError::invalid("All texts must be on one board."));
        }
        let (mut text, device) = existing(project, board, &change.target)?;
        let key = (text.uuid(), device.as_ref().map(BoardDevice::component));
        if edited.contains(&key) {
            return Err(ToolError::invalid(format!(
                "Text {} is changed twice.",
                text.uuid()
            )));
        }
        if let Some(value) = &change.text {
            printable(value)?;
            text.set_text(value.clone());
        }
        if let Some(position) = change.position {
            text.set_position(position.to_point()?);
        }
        if let Some(rotation) = change.rotation {
            text.set_rotation(angle(rotation)?);
        }
        if let Some(height) = change.height_mm {
            text.set_height(positive(height, "height_mm")?);
        }
        if let Some(width) = change.stroke_width_mm {
            text.set_stroke_width(unsigned(width, "stroke_width_mm")?);
        }
        if let Some(align) = change.align {
            text.set_align(align.apply(text.align()));
        }
        edited.push(key);
        // Several texts of one device are changed together.
        let pending = mutations.iter_mut().find_map(|m| match m {
            BoardMutation::UpdateDevice { device: other, .. }
                if Some(other.component()) == key.1 =>
            {
                Some(other)
            }
            _ => None,
        });
        match (pending, device) {
            (Some(pending), _) => {
                pending.insert_stroke_text(text);
            }
            (None, Some(mut device)) => {
                device.insert_stroke_text(text);
                mutations.push(BoardMutation::UpdateDevice { board: id, device });
            }
            (None, None) => mutations.push(BoardMutation::UpdateItem {
                board: id,
                item: BoardItem::StrokeText(text),
            }),
        }
    }
    let mut removed = Vec::new();
    for key in &args.remove {
        let target = BoardTextTarget {
            board: id.to_string(),
            component: None,
            uuid: key.clone(),
        };
        let (text, _) = existing(project, board, &target)?;
        removed.push(json!({"uuid":text.uuid(),"text":text.text()}));
        mutations.push(BoardMutation::RemoveItem {
            board: id,
            kind: BoardItemKind::StrokeText,
            uuid: text.uuid(),
        });
    }
    let counts = [hidden.len(), shown.len()];
    for device in &shown {
        let own = device.stroke_texts().values();
        let name = own.filter(|text| text.text() == NAME);
        edited.extend(name.map(|text| (text.uuid(), Some(device.component()))));
    }
    let names = hidden.into_iter().chain(shown);
    mutations.extend(names.map(|device| BoardMutation::UpdateDevice { board: id, device }));
    let done = write(session, "board_text_edit", args.expected_revision, |tx| {
        for mutation in mutations {
            tx.apply(Mutation::Board(mutation))?;
        }
        Ok(())
    })?;
    let open = session.project()?;
    let project = open.project();
    let board = project
        .board(id)
        .ok_or_else(|| ToolError::not_found("Board not found."))?;
    let mut texts = Vec::new();
    let mut unclear = Vec::new();
    for (uuid, component) in edited {
        let device = component.and_then(|c| board.device(c));
        let text = device
            .map_or(board.stroke_texts(), |d| d.stroke_texts())
            .get(&uuid)
            .ok_or_else(|| ToolError::internal("The edited text is missing."))?;
        let mut row = legend_json(project, board, text, device)?;
        if let Some(check) = silkscreen_check(project, board, text, device)? {
            if check["clear"] == false {
                unclear.push(row["rendered_text"].as_str().unwrap_or_default().to_owned());
            }
            row["check"] = check;
        }
        texts.push(row);
    }
    let mut summary = format!(
        "Added {}, changed {} and removed {} board text(s).",
        args.add.len(),
        args.change.len(),
        removed.len()
    );
    let [hidden, shown] = counts;
    if hidden + shown > 0 {
        summary.push_str(&format!(" Hid {hidden} and showed {shown} name(s)."));
    }
    let output = done.output(open, summary, json!({"texts":texts,"removed":removed}))?;
    Ok(if unclear.is_empty() {
        output
    } else {
        output.warn(format!(
            "Not clear of other items: {}. See texts[].check and move them with change.",
            unclear.join(", ")
        ))
    })
}

/// Checks a printed text against mask openings, courtyards, other texts and
/// the board edge. Other layers are not checked.
fn silkscreen_check(
    project: &Project,
    board: &Board,
    text: &BoardStrokeTextData,
    device: Option<&BoardDevice>,
) -> ToolResult<Option<Value>> {
    let settings = board.settings();
    if !settings.silkscreen_layers_top.contains(&text.layer())
        && !settings.silkscreen_layers_bot.contains(&text.layer())
    {
        return Ok(None);
    }
    let failed = |e| ToolError::internal(format!("Cannot check the text: {e}"));
    let obstacles = LegendObstacles::new(project, board, text, device).map_err(failed)?;
    let check = obstacles
        .check(project, board, text, device)
        .map_err(failed)?;
    Ok(Some(json!({
        "clear":check.clear() && obstacles.unknown_devices.is_empty(),
        "blocked_by":legend_blocked_by(&check, &obstacles.unknown_devices),
        "courtyards":legend_designators(project, &check.courtyard_overlaps),
    })))
}

/// A new page note.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NewNote {
    pub text: String,
    /// Bottom-left corner in sheet millimeters.
    pub position: PointMm,
    /// Text height, default 2.5 mm.
    #[serde(alias = "height")]
    pub height_mm: Option<f64>,
}

/// Changes of a page note. Omitted fields stay.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoteChange {
    /// UUID of the note, or its exact text if only one note has it.
    pub note: String,
    pub text: Option<String>,
    /// Bottom-left corner in sheet millimeters.
    pub position: Option<PointMm>,
    #[serde(alias = "height")]
    pub height_mm: Option<f64>,
}

/// Arguments of `schematic_note_edit`.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct NoteEditArgs {
    /// Schematic page name, index or UUID (default: first page).
    pub schematic: Option<String>,
    pub add: Vec<NewNote>,
    pub change: Vec<NoteChange>,
    /// Notes to delete, by UUID or by their exact text.
    pub remove: Vec<String>,
    /// Fail with `stale_revision` if the project revision differs.
    pub expected_revision: Option<u64>,
}

/// `schematic_note_edit`.
pub fn schematic_note_edit(session: &mut Session, args: NoteEditArgs) -> ToolResult<ToolOutput> {
    limit(args.add.len() + args.change.len() + args.remove.len())?;
    let project = session.project()?.project();
    let (_, id, sheet) = resolve::schematic(project, args.schematic.as_deref())?;
    let find = |key: &str| -> ToolResult<Text> {
        let matches: Vec<&Text> = sheet
            .texts()
            .values()
            .filter(|t| t.uuid().to_string() == key || t.text() == key)
            .collect();
        match matches.as_slice() {
            [note] if note.locked() => Err(ToolError::new(
                ErrorKind::Refused,
                format!("The note {key:?} is locked."),
            )),
            [note] => Ok((*note).clone()),
            [] => Err(ToolError::not_found(format!(
                "No note {key:?} on this page. Notes: {}.",
                sheet
                    .texts()
                    .values()
                    .map(|t| format!("{:?}", t.text()))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
            _ => Err(ToolError::invalid(format!(
                "Several notes read {key:?}. Use the UUID from schematic_get."
            ))),
        }
    };
    let mut notes = Vec::new();
    let mut mutations = Vec::new();
    let row = |note: &Text| {
        json!({"uuid":note.uuid(),"text":note.text(),"position":views::point(note.position()),
            "height":note.height().to_mm()})
    };
    for new in &args.add {
        printable(&new.text)?;
        let note = Text::new(
            Uuid::new_random(),
            Layer::SCHEMATIC_COMMENTS,
            new.text.as_str(),
            new.position.to_point()?,
            Angle::DEG0,
            positive(new.height_mm.unwrap_or(2.5), "height_mm")?,
            Alignment::default(),
            false,
        );
        notes.push(row(&note));
        mutations.push(SchematicMutation::AddText {
            schematic: id,
            text: note,
        });
    }
    let mut touched = Vec::new();
    for change in &args.change {
        let mut note = find(&change.note)?;
        touched.push(note.uuid());
        if let Some(text) = &change.text {
            printable(text)?;
            note.set_text(text.clone());
        }
        if let Some(position) = change.position {
            note.set_position(position.to_point()?);
        }
        if let Some(height) = change.height_mm {
            let height: PositiveLength = positive(height, "height_mm")?;
            note.set_height(height);
        }
        notes.push(row(&note));
        mutations.push(SchematicMutation::UpdateText {
            schematic: id,
            text: note,
        });
    }
    let mut removed = Vec::new();
    for key in &args.remove {
        let note = find(key)?;
        touched.push(note.uuid());
        removed.push(row(&note));
        mutations.push(SchematicMutation::RemoveText {
            schematic: id,
            text: note.uuid(),
        });
    }
    touched.sort_unstable();
    if touched.windows(2).any(|w| w[0] == w[1]) {
        return Err(ToolError::invalid("A note is listed twice."));
    }
    let done = write(
        session,
        "schematic_note_edit",
        args.expected_revision,
        |tx| {
            for mutation in mutations {
                tx.apply(Mutation::Schematic(mutation))?;
            }
            Ok(())
        },
    )?;
    done.output(
        session.project()?,
        format!(
            "Added {}, changed {} and removed {} page note(s).",
            args.add.len(),
            args.change.len(),
            removed.len()
        ),
        json!({"notes":notes,"removed":removed}),
    )
}
