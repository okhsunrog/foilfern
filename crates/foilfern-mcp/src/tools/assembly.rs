//! Read-only assembly artwork checks on the live board or a detached replay
//! of an exact routing patch. No upstream counterpart.

use std::{
    collections::BTreeSet,
    sync::{Arc, Weak},
};

use foilfern_core::export::BoardSide;
use foilfern_core::project::board::{
    assembly_review::{Artwork, ArtworkKind, AssemblyReview, DrillContact, LegendClip},
    drc::BoardDrcData,
};
use foilfern_core::project::{BoardId, Mutation, Project};
use foilfern_core::types::Uuid;
use foilfern_editor::ProjectEditor;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{board_edit, routing, write};
use crate::error::{ErrorKind, ToolError, ToolResult};
use crate::outcome::ToolOutput;
use crate::session::{OpenProject, Session};
use crate::{units::mm, views};

mod models;

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AssemblyArgs {
    /// Board name, index or UUID. With a candidate its board is implicit.
    pub board: Option<String>,
    /// Optional retained routing candidate to compare to the unmodified board.
    pub candidate: Option<String>,
    pub expected_revision: Option<u64>,
    /// Offset in each detail list. Summaries cover all inspected objects.
    #[serde(default)]
    pub offset: usize,
    /// Maximum rows per detail list, 1–200 (default 32).
    pub limit: Option<usize>,
}

struct Source {
    project: Weak<parking_lot::Mutex<OpenProject>>,
    revision: u64,
    candidate: Option<Uuid>,
}

pub struct AssemblyJob {
    source: Source,
    snapshot: ProjectEditor,
    patch: Vec<Mutation>,
    board: BoardId,
    offset: usize,
    limit: usize,
}

pub struct AssemblyResult(Source, ToolOutput);

pub fn prepare(session: &Session, args: AssemblyArgs) -> ToolResult<AssemblyJob> {
    let open = session.project()?;
    let project = open.project();
    write::check_revision(project, args.expected_revision)?;
    let limit = args.limit.unwrap_or(32);
    if !(1..=200).contains(&limit) {
        return Err(ToolError::invalid("Choose a limit between 1 and 200."));
    }
    let candidate = args
        .candidate
        .as_deref()
        .map(routing::candidate_id)
        .transpose()?;
    let (board, snapshot, patch) = if let Some(id) = candidate {
        let board = open
            .routing
            .candidate(id)
            .map_err(routing::routing_error)?
            .info()
            .board;
        if args.board.is_some() && board_edit::board_id(project, args.board.as_deref())? != board {
            return Err(ToolError::invalid("Select the candidate board."));
        }
        let (snapshot, patch) = open
            .routing
            .preview_snapshot(project, id)
            .map_err(routing::routing_error)?;
        (board, snapshot, patch)
    } else {
        (
            board_edit::board_id(project, args.board.as_deref())?,
            ProjectEditor::new(project.snapshot()?),
            Vec::new(),
        )
    };
    Ok(AssemblyJob {
        source: Source {
            project: Arc::downgrade(&session.shared_project().ok_or_else(ToolError::no_project)?),
            revision: project.revision(),
            candidate,
        },
        snapshot,
        patch,
        board,
        offset: args.offset,
        limit,
    })
}

fn inspect(project: &Project, board: BoardId) -> ToolResult<(BoardDrcData, AssemblyReview)> {
    let board = project
        .board(board)
        .ok_or_else(|| ToolError::not_found("Board is missing."))?;
    let data = BoardDrcData::new(project, board.id(), &board.settings().drc_settings, true)
        .map_err(|error| ToolError::invalid(error.to_string()))?;
    let review =
        AssemblyReview::inspect(&data).map_err(|error| ToolError::invalid(error.to_string()))?;
    Ok((data, review))
}

fn side(side: BoardSide) -> &'static str {
    match side {
        BoardSide::Top => "top",
        BoardSide::Bottom => "bottom",
    }
}

fn source_json(data: &BoardDrcData, obj: Artwork) -> Value {
    let kind = match obj.kind {
        ArtworkKind::Pad => "pad",
        ArtworkKind::Via => "via",
        ArtworkKind::Hole => "hole",
        ArtworkKind::Polygon => "polygon",
        ArtworkKind::Circle => "circle",
        ArtworkKind::StrokeText => "stroke_text",
    };
    let mut value = json!({"kind":kind,"uuid":obj.id});
    let device = obj.device.and_then(|id| data.devices.get(&id));
    if let Some(device) = device {
        value["device"] = json!(device.uuid);
        value["designator"] = json!(device.cmp_instance_name);
    }
    let segment = obj.segment.and_then(|id| data.segments.get(&id));
    if let Some(segment) = segment {
        value["segment"] = json!(segment.uuid);
        value["net"] = json!(segment.net_name);
    }
    if obj.kind == ArtworkKind::Pad
        && let Some(pad) = device
            .and_then(|d| d.pads.get(&obj.id))
            .or_else(|| segment.and_then(|s| s.pads.get(&obj.id)))
    {
        value["pad"] = json!(pad.lib_pkg_pad_name);
        value["net"] = json!(pad.net_name);
    }
    value
}

fn summary(review: &AssemblyReview) -> Value {
    json!({
        "vias":review.vias,"buried_vias":review.buried_vias,
        "invalid_spans":review.invalid_spans.len(),"own_mask_openings":review.open_vias,
        "land_vias":review.land_vias,"mask_vias":review.mask_vias,
        "mask_center_vias":review.mask_center_vias,"paste_vias":review.paste_vias,
        "legend_objects":review.legend_objects,"clipped_objects":review.clipped_objects,
        "drill_contacts":review.drill_contacts.len(),"legend_clips":review.legend_clips.len(),
        "complete":!review.truncated && review.invalid_spans.is_empty(),
    })
}

fn changes<T: Ord>(before: BTreeSet<T>, after: BTreeSet<T>) -> Value {
    json!({"added":after.difference(&before).count(),"removed":before.difference(&after).count()})
}

fn delta(before: &AssemblyReview, after: &AssemblyReview) -> Value {
    let via_changes = |filter: fn(&DrillContact) -> bool| {
        let vias = |r: &AssemblyReview| {
            r.drill_contacts
                .iter()
                .filter(|hit| filter(hit))
                .map(|hit| hit.via)
                .collect()
        };
        changes(vias(before), vias(after))
    };
    let clipped = |r: &AssemblyReview| {
        r.legend_clips
            .iter()
            .map(|hit| (hit.legend, hit.layer))
            .collect()
    };
    json!({
        "land_vias":via_changes(|c|c.nominal_land),
        "mask_vias":via_changes(|c|c.mask),
        "paste_vias":via_changes(|c|c.paste),
        "clipped_objects":changes(clipped(before),clipped(after)),
    })
}

// A trace merge can change the owning segment without moving a pad or via.
fn object_id(a: Artwork) -> (ArtworkKind, Option<Uuid>, Uuid) {
    (a.kind, a.device, a.id)
}

fn drill_key(c: &DrillContact) -> impl Ord + use<> {
    (
        c.via,
        side(c.side),
        object_id(c.source),
        c.nominal_land,
        c.mask,
        c.mask_center,
        c.paste,
    )
}

fn clip_key(c: &LegendClip) -> impl Ord + use<> {
    (
        side(c.side),
        c.layer,
        object_id(c.legend),
        object_id(c.mask),
    )
}

fn contact_json(data: &BoardDrcData, hit: &DrillContact, changed: Option<bool>) -> Value {
    let segment = &data.segments[&hit.segment];
    let via = &segment.vias[&hit.via];
    json!({
        "new_or_changed":changed,"via":hit.via,"net":segment.net_name,"side":side(hit.side),
        "position_mm":views::point(via.position),"drill_mm":mm(via.drill_diameter),
        "source":source_json(data,hit.source),"nominal_land":hit.nominal_land,
        "mask":hit.mask,"mask_center":hit.mask_center,"paste":hit.paste,
    })
}

fn clip_json(data: &BoardDrcData, hit: &LegendClip, introduced: Option<bool>) -> Value {
    json!({
        "introduced":introduced,"side":side(hit.side),"layer":hit.layer.id(),
        "legend":source_json(data,hit.legend),"mask":source_json(data,hit.mask),
        "bounds_mm":hit.overlap.bounds.map(views::point),
        "overlap_mm2":hit.overlap.area_mm2,
    })
}

fn page<T>(items: &[T], offset: usize, limit: usize, render: impl Fn(&T) -> Value) -> Value {
    let rows = items
        .iter()
        .skip(offset)
        .take(limit)
        .map(render)
        .collect::<Vec<_>>();
    let end = offset.saturating_add(rows.len());
    json!({"count":items.len(),"items":rows,"next_offset":(end<items.len()).then_some(end)})
}

pub fn run(job: AssemblyJob) -> ToolResult<AssemblyResult> {
    let AssemblyJob {
        source,
        mut snapshot,
        patch,
        board,
        offset,
        limit,
    } = job;
    let before = if source.candidate.is_some() {
        let (_, review) = inspect(snapshot.project(), board)?;
        snapshot.apply_mutations("Review assembly artwork", patch)?;
        Some(review)
    } else {
        None
    };
    let (data, mut review) = inspect(snapshot.project(), board)?;
    let complete = |r: &AssemblyReview| !r.truncated && r.invalid_spans.is_empty();
    let prior = before.as_ref().filter(|r| complete(r) && complete(&review));
    let drills = prior.map(|r| {
        r.drill_contacts
            .iter()
            .map(drill_key)
            .collect::<BTreeSet<_>>()
    });
    let clips = prior.map(|r| r.legend_clips.iter().map(clip_key).collect::<BTreeSet<_>>());
    let new_drill = |c: &DrillContact| drills.as_ref().map(|old| !old.contains(&drill_key(c)));
    let new_clip = |c: &LegendClip| clips.as_ref().map(|old| !old.contains(&clip_key(c)));
    if prior.is_some() {
        review
            .drill_contacts
            .sort_by_key(|c| std::cmp::Reverse(new_drill(c)));
        review
            .legend_clips
            .sort_by_key(|c| std::cmp::Reverse(new_clip(c)));
    }
    let mut result = json!({
        "project":snapshot.project().uuid(),"board":board,"base_revision":source.revision,
        "candidate":source.candidate,"summary":summary(&review),
        "arc_tolerance_mm":mm(AssemblyReview::arc_tolerance()),
        "legend_layers":{"top":data.silkscreen_layers_top,"bottom":data.silkscreen_layers_bot},
        "drill_contacts":page(&review.drill_contacts,offset,limit,|v| contact_json(&data,v,new_drill(v))),
        "legend_clips":page(&review.legend_clips,offset,limit,|v| clip_json(&data,v,new_clip(v))),
        "invalid_spans":page(&review.invalid_spans,offset,limit,|v|json!(v)),
        "truncated":review.truncated,
    });
    let models = models::review(snapshot.project(), board)?;
    result["models"] = models.json;
    let incomplete = !complete(&review) || before.as_ref().is_some_and(|r| !complete(r));
    if let Some(before) = before {
        result["before"] = summary(&before);
        if !incomplete {
            result["changes"] = delta(&before, &review);
        }
    }
    let mut out = ToolOutput::new("Reviewed assembly artwork on both board faces.", result)?
        .warnings(models.warnings);
    if incomplete {
        out = out.partial().warn("Assembly review incomplete. Check invalid drill spans and the detail cap. Counts may be lower bounds.");
    }
    if review.clipped_objects > 0 {
        out = out.warn("Legend ink intersects a mask opening and will be clipped in the plot. Inspect legend_clips.");
    }
    if review.land_vias > 0 || review.mask_vias > 0 || review.paste_vias > 0 {
        out = out.warn("Inspect via drill contacts with lands, mask or stencil openings. These observations are separate from DRC.");
    }
    Ok(AssemblyResult(source, out))
}

pub fn finish(session: &Session, report: AssemblyResult) -> ToolResult<ToolOutput> {
    let AssemblyResult(source, out) = report;
    let open = session.project()?;
    let owner = session.shared_project().ok_or_else(ToolError::no_project)?;
    if !Weak::ptr_eq(&source.project, &Arc::downgrade(&owner))
        || (if let Some(id) = source.candidate {
            open.routing
                .is_stale(open.project(), id)
                .map_err(routing::routing_error)?
        } else {
            false
        })
    {
        return Err(ToolError::new(
            ErrorKind::StaleRevision,
            "The board or candidate changed during assembly review.",
        ));
    }
    write::check_revision(open.project(), Some(source.revision))?;
    Ok(out)
}
