//! Synthetic surface contacts, independent of any particular library.
use super::*;
use crate::{
    geometry::Path,
    project::board::drc::{DrcCircle, DrcPolygon, DrcStrokeText},
    types::Angle,
};

fn positive(nm: i64) -> PositiveLength {
    PositiveLength::new(Length::new(nm)).unwrap()
}

fn bottom() -> Face<'static> {
    Face {
        side: BoardSide::Bottom,
        copper: Layer::BOT_COPPER,
        mask: Layer::BOT_STOP_MASK,
        paste: Layer::BOT_SOLDER_PASTE,
        printing: &[Layer::BOT_LEGEND, Layer::BOT_NAMES],
    }
}

fn window(layer: Layer, left: i64, right: i64) -> DrcPolygon {
    DrcPolygon {
        uuid: Uuid::new_random(),
        layer,
        line_width: Default::default(),
        filled: true,
        path: Path::rect(
            Point::from_nm(left, 4_900_000),
            Point::from_nm(right, 5_100_000),
        ),
    }
}

#[test]
fn mirrored_dot_and_absolute_instance_text_hit_only_the_printed_face() {
    let face = bottom();
    let mut surface = Surface::default();
    let mask = window(face.mask, 4_950_000, 5_050_000);
    let dot = DrcCircle {
        uuid: Uuid::new_random(),
        center: Point::from_nm(1_000_000, 0),
        diameter: positive(1_000_000),
        layer: Layer::TOP_LEGEND,
        line_width: Default::default(),
        filled: true,
    };
    let text = DrcStrokeText {
        uuid: Uuid::new_random(),
        layer: Layer::BOT_NAMES,
        position: Point::from_nm(5_000_000, 5_000_000),
        rotation: Angle::DEG0,
        mirror: false,
        height: positive(500_000),
        stroke_width: positive(100_000).into(),
        paths: vec![Path::line(
            Point::from_nm(-200_000, 0),
            Point::from_nm(200_000, 0),
            Angle::DEG0,
        )],
    };
    let component = Uuid::new_random();
    let transform = Transform::new(Point::from_nm(6_000_000, 5_000_000), Angle::DEG0, true);
    surface
        .artwork(&face, Some(component), &transform, &[], &[dot], &[text])
        .unwrap();
    // The second window touches the dot at one point. The third is on the other face.
    surface
        .artwork(
            &face,
            None,
            &Transform::default(),
            &[
                mask.clone(),
                window(face.mask, 5_500_000, 5_800_000),
                window(Layer::TOP_STOP_MASK, 4_950_000, 5_050_000),
            ],
            &[],
            &[],
        )
        .unwrap();
    let mut review = AssemblyReview::default();
    review
        .inspect_legend(&surface, &surface.index().unwrap(), &face)
        .unwrap();
    assert_eq!(review.legend_clips.len(), 2);
    assert_eq!(review.clipped_objects, 2);
    for clip in &review.legend_clips {
        assert_eq!(clip.side, BoardSide::Bottom);
        assert_eq!(clip.mask.id, mask.uuid);
        assert_eq!(clip.legend.device, Some(component));
        let expected = match clip.legend.kind {
            ArtworkKind::Circle => 0.02,
            ArtworkKind::StrokeText => 0.01,
            _ => panic!("unexpected artwork"),
        };
        assert!((clip.overlap.area_mm2 - expected).abs() < 1e-8);
    }
}

fn via() -> DrcVia {
    DrcVia {
        uuid: Uuid::new_random(),
        position: Point::from_nm(5_000_000, 5_000_000),
        drill_diameter: positive(200_000),
        size: positive(400_000),
        connected_layers: Default::default(),
        start_layer: Layer::TOP_COPPER,
        end_layer: Layer::BOT_COPPER,
        drill_layer_span: Some((Layer::TOP_COPPER, Layer::BOT_COPPER)),
        is_buried: false,
        is_blind: false,
        stop_mask_diameter_top: None,
        stop_mask_diameter_bot: Some(positive(500_000)),
    }
}

#[test]
fn drill_edge_and_center_are_independent_and_the_vias_own_opening_is_excluded() {
    let face = bottom();
    let mut surface = Surface::default();
    let via = via();
    let segment = Uuid::new_random();
    let own = Artwork {
        kind: ArtworkKind::Via,
        id: via.uuid,
        device: None,
        segment: Some(segment),
    };
    surface
        .add(&face, own, face.mask, |g| {
            g.add_hole(
                positive(500_000),
                &NonEmptyPath::from_point(via.position),
                &Transform::default(),
                Length::ZERO,
            )
        })
        .unwrap();
    surface
        .artwork(
            &face,
            None,
            &Transform::default(),
            &[
                window(face.mask, 5_080_000, 5_200_000),
                window(face.paste, 5_110_000, 5_200_000),
            ],
            &[],
            &[],
        )
        .unwrap();
    let mut review = AssemblyReview::default();
    review
        .inspect_drill(&surface, &surface.index().unwrap(), &face, segment, &via)
        .unwrap();
    assert_eq!(review.drill_contacts.len(), 1);
    let contact = &review.drill_contacts[0];
    assert!(contact.mask);
    assert!(!contact.mask_center);
    assert!(!contact.paste);
    assert!(!contact.nominal_land);
    assert_eq!(contact.source.kind, ArtworkKind::Polygon);
}

#[test]
fn drill_visibility_follows_the_resolved_span() {
    let mut v = via();
    let inner1 = Layer::inner_copper(1).unwrap();
    let inner2 = Layer::inner_copper(2).unwrap();
    for (span, top, bottom) in [
        (v.drill_layer_span, true, true),
        (Some((v.start_layer, inner1)), true, false),
        (Some((inner1, inner2)), false, false),
        (Some((inner2, v.end_layer)), false, true),
        (None, false, false),
    ] {
        v.drill_layer_span = span;
        assert_eq!(reaches(&v, BoardSide::Top), top);
        assert_eq!(reaches(&v, BoardSide::Bottom), bottom);
    }
}
