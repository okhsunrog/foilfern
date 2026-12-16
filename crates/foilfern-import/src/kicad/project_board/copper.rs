//! Reconstruct native, editable copper from KiCad coordinates. The file
//! format has no junction IDs. Split straight runs at existing anchors
//! and T junctions, without shortening them or welding nearby nets.

use std::collections::{BTreeMap, BTreeSet};

use foilfern_core::geometry::{Junction, Path, Trace, TraceAnchor, Via};
use foilfern_core::project::board::{
    BoardNetSegment, BoardNetSegmentSplitter, BoardPhysicalGeometry,
};
use foilfern_core::project::{BoardId, NetSignalId, Project};
use foilfern_core::types::{Layer, Length, Point, PositiveLength, Uuid};
use foilfern_core::utils::message_logger::MessageLogger;
use foilfern_core::utils::transform::Transform;
mod contacts;
mod thermal;

use super::super::KiCadTypeConverter;
use super::{BoardSource, Error, Result, copper_layer, find_net, invalid, point, positive};

type Net = Option<NetSignalId>;
type Key = (Net, Layer);

#[derive(Default)]
struct Copper {
    anchors: BTreeMap<Key, BTreeMap<Point, TraceAnchor>>,
    networks: BTreeMap<Net, BoardNetSegmentSplitter>,
}

impl Copper {
    fn register(&mut self, key: Key, pos: Point, anchor: TraceAnchor, width: PositiveLength) {
        let entries = self.anchors.entry(key).or_default();
        if let Some(old) = entries.insert(pos, anchor)
            && old != anchor
        {
            // Distinct coincident anchors still need a topological link.
            self.line(key, old, anchor, width);
        }
    }

    fn line(&mut self, (net, layer): Key, a: TraceAnchor, b: TraceAnchor, width: PositiveLength) {
        self.networks.entry(net).or_default().add_trace(
            &Trace::new(Uuid::new_random(), layer, width, a, b),
            Uuid::new_random,
        );
    }

    fn anchor(&mut self, key: Key, pos: Point) -> TraceAnchor {
        *self
            .anchors
            .entry(key)
            .or_default()
            .entry(pos)
            .or_insert_with(|| {
                let junction = Junction::new(Uuid::new_random(), pos);
                let anchor = TraceAnchor::Junction(junction.uuid());
                self.networks
                    .entry(key.0)
                    .or_default()
                    .add_junction(junction);
                anchor
            })
    }
}

impl BoardSource {
    pub(super) fn import_copper(
        &self,
        project: &mut Project,
        board: BoardId,
        log: &MessageLogger<'_>,
    ) -> Result<()> {
        let b = project.board(board).ok_or(Error::Logic("missing board"))?;
        let layers = b.copper_layers();
        let net_of = |node| {
            self.net_name(node)?
                .map(|key| find_net(project, key))
                .transpose()
        };
        let mut copper = Copper::default();
        let mut contacts = contacts::Contacts::default();
        let thermal = self.routing == super::super::BoardRouting::RerouteThermal;
        let mut arrays = thermal::PadArrays::default();
        let mut lands: BTreeMap<Key, Vec<(Point, Length)>> = BTreeMap::new();
        let minimum = b
            .settings()
            .drc_settings
            .min_copper_width()
            .get()
            .max(Length::new(1));
        let minimum = PositiveLength::new(minimum)?;
        for dev in b.devices().values() {
            for pad in dev.pads(project.library(), project.circuit())? {
                let Some(net) = pad.net() else { continue };
                let transform = Transform::new(pad.position(), pad.rotation(), pad.mirrored());
                let geometries = pad.geometries(&layers, &b.settings().design_rules, &layers);
                for &layer in layers.iter().filter(|l| pad.is_on_layer(**l)) {
                    if let Some(shapes) = geometries.get(&layer) {
                        for shape in shapes {
                            let outlines: Vec<_> = shape
                                .to_outlines()?
                                .iter()
                                .map(|p| transform.map(p))
                                .collect();
                            if thermal && !pad.properties().is_tht() {
                                arrays.add_pad(net, &outlines)?;
                            }
                            contacts.pad((Some(net), layer), pad.position(), outlines);
                            lands
                                .entry((Some(net), layer))
                                .or_default()
                                .push((pad.position(), shape.width().max(shape.height()) / 2));
                        }
                    }
                    copper.register(
                        (Some(net), layer),
                        pad.position(),
                        pad.trace_anchor(),
                        minimum,
                    );
                }
            }
        }
        let masks = super::surface::ViaMasks::new(self)?;
        let mut asymmetric = false;
        let mut vias = vec![];
        for node in self.root.children_named("via") {
            let net = net_of(node)?;
            let position = point(node, "at")?;
            let size = positive(node.child_value("size/@0")?)?;
            let drill = node
                .child("drill")
                .map(|d| positive(d.child_value("@0")?))
                .transpose()?;
            let start = copper_layer(node.required_child("layers/@0")?.value()?)?;
            let end = copper_layer(node.required_child("layers/@1")?.value()?)?;
            if !layers.contains(&start) || !layers.contains(&end) {
                return Err(invalid("Via spans a disabled copper layer."));
            }
            if thermal
                && (start != Layer::TOP_COPPER
                    || end != Layer::BOT_COPPER
                    || net.is_none()
                    || drill.is_none())
            {
                continue;
            }
            let (exposure, mixed) = masks.exposure(node, start, end)?;
            let via = Via::new(
                Uuid::new_random(),
                start,
                end,
                position,
                drill,
                Some(size),
                exposure,
            )?;
            if thermal && let Some(n) = net {
                arrays.record(n, position, size)?;
            }
            vias.push((net, via, size, mixed));
        }
        let keep = arrays.retained();
        if thermal {
            log.info(&format!(
                "Omitted KiCad tracks and retained {} existing through vias in surface-pad arrays.",
                keep.len()
            ));
        }
        for (net, via, size, mixed) in vias {
            let position = via.position();
            if thermal && !net.is_some_and(|id| keep.contains(&(id, position))) {
                continue;
            }
            asymmetric |= mixed;
            for &layer in &layers {
                if (via.start_layer().copper_number()..=via.end_layer().copper_number())
                    .contains(&layer.copper_number())
                {
                    lands
                        .entry((net, layer))
                        .or_default()
                        .push((position, size.get() / 2));
                    contacts.end((net, layer), position, size);
                    copper.register(
                        (net, layer),
                        position,
                        TraceAnchor::Via(via.uuid()),
                        minimum.min(size),
                    );
                }
            }
            copper.networks.entry(net).or_default().add_via(via, false);
        }
        if asymmetric {
            log.warning("KiCad specifies different tenting on the two faces of a through via. The native via exposes both faces.");
        }
        let mut runs = Vec::new();
        let mut sites: BTreeMap<Key, BTreeSet<Point>> = BTreeMap::new();
        // Keep only free caps. An ordinary bend or an arc flattened to a
        // polyline must not multiply the number of projection candidates.
        let mut tips = BTreeMap::new();
        for node in self
            .root
            .children_named("segment")
            .chain(self.root.children_named("arc"))
            .take_while(|_| !thermal)
        {
            let layer = copper_layer(node.required_child("layer/@0")?.value()?)?;
            if !layers.contains(&layer) {
                return Err(invalid("Trace on a disabled copper layer."));
            }
            let key = (net_of(node)?, layer);
            let width = positive(node.child_value("width/@0")?)?;
            let (a, b) = (point(node, "start")?, point(node, "end")?);
            let angle = if node.name()? == "arc" {
                KiCadTypeConverter::convert_arc(a, point(node, "mid")?, b)
            } else {
                foilfern_core::types::Angle::DEG0
            };
            let path =
                Path::line(a, b, angle).flattened_arcs(BoardPhysicalGeometry::arc_tolerance());
            for segment in path.vertices().windows(2) {
                let (a, b) = (segment[0].pos, segment[1].pos);
                if a != b {
                    sites.entry(key).or_default().extend([a, b]);
                    if key.0.is_some() {
                        for end in [a, b] {
                            tips.entry((key, end))
                                .and_modify(|r| *r = None)
                                .or_insert(Some(width.get() / 2));
                        }
                    }
                    runs.push((key, a, b, width));
                }
            }
        }
        if !thermal && self.root.child("arc").is_some() {
            log.warning("Curved KiCad tracks were flattened into native straight segments at 0.005 mm arc tolerance.");
        }
        for (key, anchors) in &copper.anchors {
            sites
                .entry(*key)
                .or_default()
                .extend(anchors.keys().copied());
        }
        // A track may end against the side of another track without
        // reaching its axis. Split at the exact projection. Contacts::connect
        // still has to prove that a minimum-width link fits inside the two
        // copper caps. No centerline is pulled off its original position.
        for ((key, position), radius) in tips {
            if let Some(radius) = radius {
                lands.entry(key).or_default().push((position, radius));
            }
        }
        let mut reach = BTreeMap::new();
        for (&key, points) in &mut lands {
            points.sort_unstable_by_key(|(point, _)| point.x);
            if let Some(max) = points.iter().map(|(_, r)| *r).max() {
                reach.insert(key, max);
            }
        }
        for &(key, a, b, width) in &runs {
            let (Some(points), Some(&radius)) = (lands.get(&key), reach.get(&key)) else {
                continue;
            };
            let margin = radius + width.get() / 2;
            let x0 = a.x.min(b.x) - margin;
            let x1 = a.x.max(b.x) + margin;
            let begin = points.partition_point(|(p, _)| p.x < x0);
            for &(pos, radius) in points[begin..].iter().take_while(|(p, _)| p.x <= x1) {
                if pos == a
                    || pos == b
                    || pos.y < a.y.min(b.y) - margin
                    || pos.y > a.y.max(b.y) + margin
                {
                    continue;
                }
                let (distance, nearest) =
                    foilfern_core::utils::toolbox::shortest_distance_between_point_and_line(
                        pos, a, b,
                    );
                if nearest != a
                    && nearest != b
                    && distance.get() < radius + width.get() / 2
                    && super::super::project_import::on_segment(nearest, a, b)
                {
                    sites.entry(key).or_default().insert(nearest);
                }
            }
        }
        for (key, a, b, width) in runs {
            let mut previous = None;
            for &pos in sites[&key]
                .range(a.min(b)..=a.max(b))
                .filter(|p| super::super::project_import::on_segment(**p, a, b))
            {
                let current = copper.anchor(key, pos);
                contacts.end(key, pos, width);
                if let Some(prior) = previous {
                    copper.line(key, prior, current, width);
                    contacts.edge(prior, current);
                }
                previous = Some(current);
            }
        }
        let added = contacts.connect(&mut copper, minimum)?;
        if added != 0 {
            log.info(&format!(
                "Added {added} native anchor links within existing KiCad copper."
            ));
        }
        for (net, splitter) in copper.networks {
            for s in splitter.split() {
                project.add_board_net_segment(
                    board,
                    BoardNetSegment::with_elements(
                        Uuid::new_random(),
                        net,
                        s.pads,
                        s.vias,
                        s.junctions,
                        s.traces,
                    ),
                )?;
            }
        }
        resolve_plane_contacts(project, board, minimum, log)
    }
}

// Native air wires test plane inclusion at the anchor centre. KiCad
// also connects a via when only part of its annulus enters a pour.
// For reported opens, expose a point on the plated ring to the plane.
// The whole link lies inside the via disk, including the end cap.
fn resolve_plane_contacts(
    project: &mut Project,
    board: BoardId,
    width: PositiveLength,
    log: &MessageLogger<'_>,
) -> Result<()> {
    use foilfern_core::project::board::{BoardAirWiresBuilder, BoardSegmentElements};
    use foilfern_core::project::{BoardMutation, BoardNetSegmentRef, Mutation};
    use foilfern_core::utils::painter_path::PainterPathPx;
    let model = project.board(board).ok_or(Error::Logic("missing board"))?;
    if model.planes().is_empty() || model.net_segments().values().all(|s| s.vias().is_empty()) {
        return Ok(());
    }
    let Some(job) = project
        .plane_job(board, None)
        .map_err(|e| invalid(e.to_string()))?
    else {
        return Ok(());
    };
    let fill = job.run();
    fill.check().map_err(|e| invalid(e.to_string()))?;
    let wires = BoardAirWiresBuilder::new(model, project.library(), project.circuit());
    let mut unresolved = BTreeSet::new();
    for &net in project.circuit().net_signals().keys() {
        for wire in wires.build_air_wires_with_fragments(net, &fill.planes) {
            for endpoint in [wire.p1(), wire.p2()] {
                if let TraceAnchor::Via(id) = endpoint {
                    unresolved.insert(id);
                }
            }
        }
    }
    let mut changes = Vec::new();
    for (&id, seg) in model.net_segments() {
        let mut elements = BoardSegmentElements::default();
        for via in seg
            .vias()
            .values()
            .filter(|v| unresolved.contains(&v.uuid()))
        {
            let (Some(size), Some(drill)) = (via.size(), via.drill_diameter()) else {
                continue;
            };
            let reach = (size.get() - width.get()) / 2 - Length::new(1);
            if reach <= drill.get() / 2 {
                continue;
            }
            let origin = via.position();
            let span = via.start_layer().copper_number()..=via.end_layer().copper_number();
            for plane in model
                .planes()
                .values()
                .filter(|p| p.net() == seg.net() && span.contains(&p.layer().copper_number()))
            {
                let Some(fragments) = fill.planes.get(&plane.id()) else {
                    continue;
                };
                for path in fragments {
                    let area = PainterPathPx::from_paths([path]);
                    if area.contains_point(origin.to_px()) {
                        continue;
                    }
                    // Sample only the annulus. A missing contact remains an
                    // ordinary open for the caller to inspect.
                    let Some(end) = (0..8)
                        .map(|i| {
                            origin
                                + Point::new(reach, Length::ZERO)
                                    .rotated(foilfern_core::types::Angle::DEG45 * i, Point::ORIGIN)
                        })
                        .find(|p| area.contains_point(p.to_px()))
                    else {
                        continue;
                    };
                    let junction = Junction::new(Uuid::new_random(), end);
                    elements.traces.push(Trace::new(
                        Uuid::new_random(),
                        plane.layer(),
                        width,
                        TraceAnchor::Via(via.uuid()),
                        TraceAnchor::Junction(junction.uuid()),
                    ));
                    elements.junctions.push(junction);
                }
            }
        }
        if !elements.is_empty() {
            changes.push(BoardMutation::AddNetSegmentElements {
                segment: BoardNetSegmentRef { board, segment: id },
                elements,
            });
        }
    }
    if !changes.is_empty() {
        log.info("Added native anchors inside via annuli touching same-net plane edges.");
        for change in changes {
            project.apply(Mutation::Board(change))?;
        }
    }
    Ok(())
}
