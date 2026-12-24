//! Rough ways given by landmarks, for one line and for several side by side.

use foilfern_mcp::Session;
use foilfern_mcp::outcome::ToolOutput;
use foilfern_mcp::tools::routing;
use serde_json::{Value, json};

use crate::routing_candidates::{args, board_session};

fn prepare(session: &mut Session, sketches: Value) -> ToolOutput {
    routing::routing_prepare(session, args(json!({ "sketches": sketches }))).unwrap()
}

fn number(value: &Value) -> f64 {
    value.as_f64().unwrap_or_else(|| panic!("{value}"))
}

/// Both nets of the board, from R1 to R2 below the parts.
fn both(path: Value) -> Value {
    json!([{"lines": [{"from": "R1.1", "to": "R2.1"}, {"from": "R1.2", "to": "R2.2"}],
        "path": path}])
}

#[test]
fn a_bus_takes_the_way_past_the_landmarks_side_by_side() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let path = json!([{"below": "R1", "distance": 4}, {"below": "R2", "distance": 4}]);
    let found = prepare(&mut session, both(path));
    assert_eq!(
        found.result["validation"]["acceptable"], true,
        "{:#}",
        found.result
    );
    assert_eq!(found.result["validation"]["after"]["unrouted"], 0);
    let sketch = &found.result["routing"]["sketches"][0];
    assert_eq!(sketch["side_by_side"], true, "{sketch:#}");
    assert!(sketch.get("shortage").is_none());
    let lines = sketch["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 2);
    // The longest piece of each line runs below the parts, next to the other.
    let mut heights = Vec::new();
    for line in lines {
        assert_eq!(line["routed"], true);
        assert!(number(&line["length_mm"]) > 14., "{line}");
        let points = line["path"][0]["points_mm"].as_array().unwrap();
        let length = |pair: &[Value]| (number(&pair[1][0]) - number(&pair[0][0])).abs();
        let longest = points
            .windows(2)
            .max_by(|a, b| length(a).total_cmp(&length(b)));
        let longest = longest.unwrap();
        assert!(
            length(longest) > 5. && longest[0][1] == longest[1][1],
            "{line}"
        );
        heights.push(number(&longest[0][1]));
    }
    assert!(heights.iter().all(|y| *y < 7.5), "{heights:?}");
    let apart = (heights[0] - heights[1]).abs();
    let width = number(&sketch["width_mm"]);
    assert!((0.4..=width).contains(&apart), "{apart} of {width}");
}

#[test]
fn one_line_changes_the_layer_where_the_sketch_says() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let line = json!([{"lines": [{"from": "R1.1", "to": "R2.1", "width": 0.3}],
        "path": [{"x": 5, "y": 4, "layer": "bottom"}, {"x": 15, "y": 4, "layer": "top"}],
        "corridor_mm": 1}]);
    let found = prepare(&mut session, line);
    let sketch = &found.result["routing"]["sketches"][0];
    // Only this net, the other one stays open.
    assert_eq!(found.result["validation"]["after"]["unrouted"], 1);
    assert!(sketch.get("side_by_side").is_none());
    let path = sketch["lines"][0]["path"].as_array().unwrap();
    let layers: Vec<_> = path.iter().map(|piece| &piece["layer"]).collect();
    assert_eq!(layers, ["top_cu", "bot_cu", "top_cu"], "{sketch:#}");
    let change = &path[1]["points_mm"][0];
    assert!((number(&change[0]) - 5.).abs() <= 1. && (number(&change[1]) - 4.).abs() <= 1.);
}

#[test]
fn a_way_without_room_says_what_is_missing() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    // Too narrow a corridor for two lines.
    let mut narrow = both(json!([{"below": "R1", "distance": 4}, {"below": "R2", "distance": 4}]));
    narrow[0]["corridor_mm"] = json!(0.15);
    let found = prepare(&mut session, narrow);
    let sketch = &found.result["routing"]["sketches"][0];
    assert_eq!(sketch["side_by_side"], false);
    let shortage = &sketch["shortage"];
    assert!(
        number(&shortage["available_mm"]) < number(&shortage["needed_mm"]),
        "{shortage}"
    );
    assert_eq!(shortage["between"][0], "the edge of the corridor");
    let warned = found
        .warnings
        .iter()
        .any(|w| w.contains("do not fit side by side"));
    assert!(warned, "{:?}", found.warnings);

    // A way through the pads of the other net.
    let through = json!([{"lines": [{"from": "R1.1", "to": "R2.1", "width": 1.0}],
        "path": [{"pad": "R1.2"}, {"pad": "R2.2"}], "corridor_mm": 0.5}]);
    let found = prepare(&mut session, through);
    let line = &found.result["routing"]["sketches"][0]["lines"][0];
    assert_eq!(line["routed"], false, "{line:#}");
    let warned = found
        .warnings
        .iter()
        .any(|w| w.contains("No way for A in its corridor"));
    assert!(warned, "{:?}", found.warnings);
}

#[test]
fn mistakes_in_a_sketch_are_explained() {
    let temp = tempfile::tempdir().unwrap();
    let session = board_session(temp.path());
    let fails = |sketch: Value| {
        let request = args(json!({ "sketches": [sketch] }));
        let job = routing::prepare_job(&session, request);
        let result = job.and_then(routing::run_job);
        result.err().unwrap().message
    };
    let line = json!([{"from": "R1.1", "to": "R2.1"}]);
    assert!(fails(json!({"lines": [{"from": "R1.1", "to": "R2.2"}]})).contains("one net"));
    assert!(fails(json!({"lines": []})).contains("1 to 16 lines"));
    let place = |place: Value| fails(json!({"lines": line, "path": [place]}));
    assert!(place(json!({"x": 1})).contains("both x and y"));
    assert!(place(json!({"x": 1, "y": 2, "left_of": "R1"})).contains("exactly one"));
    assert!(place(json!({"between": ["R1", "R9"]})).contains("R9"));
    assert!(place(json!({"x": 5, "y": 5, "layer": "inner1"})).contains("not enabled"));
    let twice = json!([{"from": "R1.1", "to": "R2.1"}, {"from": "R2.1", "to": "R1.1"}]);
    assert!(fails(json!({"lines": twice})).contains("more than one line"));
}
