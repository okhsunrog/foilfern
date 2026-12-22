//! Exercise the public CLI with a private workspace and no network or paid OCR.
use lopdf::{Document, Object, dictionary};
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

pub(super) fn pdf(root: &Path, id: &str, count: usize) {
    let dir = root.join("docs/datasheets");
    fs::create_dir_all(&dir).unwrap();
    let mut doc = Document::with_version("1.5");
    let pages = doc.new_object_id();
    let kids: Vec<Object> = (0..count)
        .map(|_| {
            doc.add_object(dictionary!{
        "Type"=>"Page","Parent"=>pages,"MediaBox"=>vec![0.into(),0.into(),100.into(),100.into()]
    }).into()
        })
        .collect();
    doc.objects.insert(
        pages,
        dictionary! {"Type"=>"Pages","Kids"=>kids,"Count"=>count as i64}.into(),
    );
    let root = doc.add_object(dictionary! {"Type"=>"Catalog","Pages"=>pages});
    doc.trailer.set("Root", root);
    doc.save(dir.join(format!("{id}.pdf"))).unwrap();
}

pub(super) fn call(base: &Path, tool: &str, args: Value, budget: u32) -> Value {
    raw_response(base, "ws", tool, args, budget)["structuredContent"].clone()
}

/// As [`call`], with another workspace of the same user.
pub(super) fn call_in(base: &Path, workspace: &str, tool: &str, args: Value, budget: u32) -> Value {
    raw_response(base, workspace, tool, args, budget)["structuredContent"].clone()
}

fn raw_response(base: &Path, workspace: &str, tool: &str, args: Value, budget: u32) -> Value {
    let mut command = Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    if base.join("bin").is_dir() {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let dirs = std::iter::once(base.join("bin")).chain(std::env::split_paths(&path));
        command.env("PATH", std::env::join_paths(dirs).unwrap());
    }
    let output = command
        .env("MISTRAL_API_KEY", "fake")
        .env("FOILFERN_DOCS_OCR_MAX_PAGES", budget.to_string())
        .env("FOILFERN_MISTRAL_OCR", base.join("fake-ocr"))
        .env("FOILFERN_DOCS_CACHE", base.join("user-cache"))
        .env("FIXTURE", base)
        .arg("--workspace")
        .arg(base.join(workspace))
        .args(["call", tool, &args.to_string()])
        .output()
        .unwrap();
    let record: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&output.stderr)));
    record["response"].clone()
}

#[test]
#[cfg(unix)]
fn incremental_ocr_host_cap_and_workspace_reuse() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let project = base.join("project");
    pdf(&project, "demo", 4);
    let fake = base.join("fake-ocr");
    image::RgbImage::new(4, 4)
        .save(base.join("img.png"))
        .unwrap();
    fs::write(&fake,r#"#!/usr/bin/env bash
set -eu
test -s "$1" && test "$2 $3 $4 $6" = "--images separate --pages --output" || exit 3
echo "$5" >> "$FIXTURE/pages"
stem=$(basename "$7" .md)
images="${stem}_images"
mkdir -p "$(dirname "$7")/$images"
for page in ${5//,/ }; do
  cp "$FIXTURE/img.png" "$(dirname "$7")/$images/$page.png"
  printf '# Page %s\n\nPin diagram %s\n\n![fig](%s/%s.png)\n\n' "$page" "$page" "$images" "$page" >> "$7"
done
"#).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let args = json!({"directory":project,"documents":[{"id":"demo","pdf":"datasheets/demo.pdf","parts":["ABC-1"]}],"ocr_missing":true,"max_ocr_pages":99});
    let off = call(base, "docs_sync", args.clone(), 0);
    assert_eq!(
        off["result"]["details"][0]["status"], "missing_pages",
        "{off}"
    );
    assert!(!base.join("pages").exists());
    let a = call(base, "docs_sync", args.clone(), 3);
    assert_eq!(a["result"]["stats"]["ocr_pages"], 3, "{a}");
    let b = call(base, "docs_sync", args.clone(), 3);
    assert_eq!(b["result"]["stats"]["ready"], 1, "{b}");
    assert_eq!(b["result"]["stats"]["ocr_pages"], 1);
    let idx = project.join("docs/index.json");
    let before = fs::read_to_string(&idx).unwrap();
    let c = call(base, "docs_sync", args.clone(), 3);
    assert_eq!(c["result"]["stats"]["ocr_calls"], 0);
    assert_eq!(fs::read_to_string(idx).unwrap(), before);
    fs::remove_file(project.join("docs/ocr/demo_images/1.png")).unwrap();
    let d = call(base, "docs_sync", args, 3);
    assert_eq!(d["result"]["stats"]["images"], 4, "{d}");
    let second = base.join("second");
    fs::create_dir(&second).unwrap();
    let batch = call(
        base,
        "parts_acquire",
        json!({"docs":"ensure","docs_directory":second,"cache":"offline","parts":[{"native":"ABC-1"},{"native":"unknown"}]}),
        99,
    );
    assert_eq!(batch["result"]["ready"], 0, "{batch}");
    assert_eq!(batch["result"]["docs"]["stats"]["restored"], 1, "{batch}");
    assert_eq!(batch["result"]["docs"]["stats"]["ready"], 1, "{batch}");
    assert_eq!(batch["result"]["docs"]["missing"], json!(["unknown"]));
    let found = call(
        base,
        "docs_query",
        json!({"directory":second,"part":"abc-1","query":"pin diagram","pages":[4],"include_images":true}),
        0,
    );
    assert_eq!(found["result"]["hits"][0]["page"], 4, "{found}");
    assert_eq!(found["result"]["hits"][0]["previews"][0]["index"], 0);
    assert_eq!(
        fs::read_to_string(base.join("pages")).unwrap(),
        "1,2,3\n4\n"
    );
}

#[test]
fn missing_catalog_reports_relative_path_without_indexing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let missing = call(
        root,
        "docs_sync",
        json!({"directory":root,"catalog":"missing-rev.md"}),
        0,
    );
    assert_eq!(missing["error"]["kind"], "io", "{missing}");
    let message = missing["error"]["message"].as_str().unwrap();
    assert!(message.contains("missing-rev.md"), "{message}");
    assert!(!message.contains(root.to_str().unwrap()), "{message}");
    assert!(!root.join("docs/index.json").exists());
}

#[test]
fn catalog_revision_local_changes_and_conflicts() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    pdf(root, "demo-r2", 1);
    pdf(root, "demo", 1);
    fs::create_dir(root.join("docs/ocr")).unwrap();
    let md = root.join("docs/ocr/demo-r2.md");
    fs::write(&md, "# Page 1\nRevision B\n").unwrap();
    fs::write(root.join("docs/ocr/demo.md"), "Revision A").unwrap();
    fs::write(
        root.join("rev.md"),
        "| DEMO, B | [PDF](docs/datasheets/demo-r2.pdf) | [OCR](docs/ocr/demo-r2.md) |\n",
    )
    .unwrap();
    let selected = call(
        root,
        "docs_sync",
        json!({"directory":root,"catalog":"rev.md"}),
        0,
    );
    assert_eq!(selected["result"]["documents"], 1, "{selected}");
    let all = call(root, "docs_sync", json!({"directory":root}), 0);
    assert_eq!(all["result"]["documents"], 2);
    let args = json!({"directory":root,"part":"DEMO"});
    let found = call(root, "docs_query", args.clone(), 0);
    assert_eq!(found["result"]["total"], 1, "{found}");
    assert_eq!(found["result"]["hits"][0]["revision"], "B");
    fs::write(&md, "Edited manually").unwrap();
    assert_eq!(
        call(root, "docs_query", args.clone(), 0)["outcome"],
        "failed"
    );
    let changed = call(root, "docs_sync", json!({"directory":root}), 0);
    assert_eq!(
        changed["result"]["details"][0]["status"], "modified",
        "{changed}"
    );
    pdf(root, "demo-r2", 3);
    let stale = call(root, "docs_sync", json!({"directory":root}), 0);
    assert_eq!(stale["result"]["details"][0]["status"], "failed", "{stale}");
    assert_eq!(call(root, "docs_query", args, 0)["outcome"], "failed");
    assert_eq!(fs::read_to_string(md).unwrap(), "Edited manually");
}

#[test]
fn unsafe_paths_and_non_https_are_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    for spec in [
        json!({"id":"../x"}),
        json!({"id":"x","pdf":"datasheets/../../x.pdf"}),
    ] {
        let out = call(
            base,
            "docs_sync",
            json!({"directory":base,"documents":[spec]}),
            0,
        );
        assert_eq!(out["outcome"], "failed", "{out}");
    }
    let out = call(
        base,
        "docs_sync",
        json!({"directory":base,"documents":[{"id":"x","url":"http://localhost/x"}],"download_missing":true}),
        0,
    );
    assert_eq!(out["outcome"], "failed", "{out}");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(base, base.join("docs/ocr/symlink")).unwrap();
        pdf(base, "x", 1);
        let out = call(
            base,
            "docs_sync",
            json!({"directory":base,"documents":[{"id":"x","pdf":"datasheets/x.pdf","ocr":"ocr/symlink/x.md"}]}),
            0,
        );
        assert_eq!(out["result"]["details"][0]["status"], "failed", "{out}");
    }
}

#[test]
#[cfg(unix)]
fn pending_links_and_incomplete_ocr_preserve_originals() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let offline = call(
        root,
        "docs_sync",
        json!({"directory":root,"documents":[
            {"id":"demo","pdf":"datasheets/demo.pdf","parts":["Part1"],"url":"https://example.org/demo.pdf"}
        ]}),
        0,
    );
    assert_eq!(offline["result"]["documents"], 1);
    assert_eq!(offline["result"]["stats"]["downloaded"], 0);
    pdf(root, "demo", 2);
    let fake = root.join("fake-ocr");
    fs::write(
        &fake,
        r#"#!/usr/bin/env bash
mkdir -p "$(dirname "$7")"
echo '# Page 1' > "$7"
echo '![a](missing.png)' >> "$7"
"#,
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let out = call(
        root,
        "docs_sync",
        json!({"directory":root,"ocr_missing":true}),
        2,
    );
    assert_eq!(
        out["result"]["details"][0]["parts"],
        json!(["Part1"]),
        "{out}"
    );
    assert_eq!(out["result"]["stats"]["ocr_calls"], 1);
    assert_eq!(out["result"]["stats"]["ready"], 0);
    assert!(!root.join("docs/ocr/demo.md").exists());
    assert!(root.join("docs/datasheets/demo.pdf").exists());
}

pub(super) fn grid_spec(base: &Path) -> Value {
    let root = base.join("project");
    pdf(&root, "vendor", 2);
    let sync = call(
        base,
        "docs_sync",
        json!({
            "directory":root, "documents":[{"id":"vendor","pdf":"datasheets/vendor.pdf","parts":["TEST-6","TEST-6B"]}]
        }),
        0,
    );
    assert_eq!(sync["result"]["documents"], 1, "{sync}");
    let index: Value =
        serde_json::from_slice(&fs::read(root.join("docs/index.json")).unwrap()).unwrap();
    json!({
        "directory":root, "document":"vendor","sha256":index["documents"]["vendor"]["sha256"],"pages":[1,2],
        "mpn":"TEST-6","manufacturer":"Test","variant":"WLCSP-6",
        "grid":{"rows":"AC","columns":3,"pitch_mm":0.5,"body_mm":[2.0,1.5],"copper_mm":0.24,"mask_mm":0.33},
        "signals":[
            {"name":"VDD","pads":"A1:C2","side":"left","role":"power","required":true},
            {"name":"IO","pads":"A3","side":"right","role":"inout","required":false},
            {"name":"GND","pads":"C3","side":"right","role":"power","required":true}
        ]
    })
}

#[test]
fn create_grid_rejects_bad_ball_maps_and_stale_reviews() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let spec = grid_spec(base);
    for (path, value) in [
        ("/grid/rows", json!("AA")),
        ("/grid/mask_mm", json!(0.24)),
        ("/grid/mask_mm", json!(0.5)),
        ("/grid/body_mm/0", json!(1.1)),
        ("/signals/0/pads", json!("A1:B2")),
        ("/signals/0/pads", json!("A1,A2,C1")),
        ("/signals/0/pads", json!("A1:C2,C3")),
        ("/signals/0/pads", json!("C2:A1")),
        ("/signals/1/name", json!("VDD")),
        ("/pages", json!([3])),
    ] {
        let mut bad = spec.clone();
        *bad.pointer_mut(path).unwrap() = value;
        let result = call(base, "part_create_preview", bad, 0);
        assert_eq!(result["outcome"], "failed", "{path} {result}");
    }
    let review = call(base, "part_create_preview", spec, 0);
    let apply = &review["result"]["apply"];
    assert!(apply["digest"].is_string(), "{review}");
    let mut changed = apply.clone();
    changed["spec"]["signals"][1]["required"] = json!(true);
    assert_eq!(
        call(base, "part_create_apply", changed, 0)["error"]["kind"],
        "conflict"
    );
    pdf(&base.join("project"), "vendor", 3);
    assert_eq!(
        call(base, "part_create_apply", apply.clone(), 0)["error"]["kind"],
        "conflict"
    );
    assert!(
        !base
            .join("ws/data/libraries/local/CreatedParts.lplib")
            .exists()
    );
}

#[test]
fn ball_grid_accepts_explicit_stencil_diameters_on_both_sides_of_copper_size() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let mut spec = grid_spec(base);
    for bad in [0., -0.2, 0.34, 0.239999] {
        spec["grid"]["paste_mm"] = json!(bad);
        let review = call(base, "part_create_preview", spec.clone(), 0);
        assert_eq!(review["outcome"], "failed", "{review}");
    }
    for (name, diameter, inset) in [("TEST-6", 0.22, 0.01), ("TEST-6B", 0.26, -0.01)] {
        spec["mpn"] = json!(name);
        spec["grid"]["paste_mm"] = json!(diameter);
        let review = call(base, "part_create_preview", spec.clone(), 0);
        let result = &review["result"];
        assert_eq!(result["paste_diameter_mm"], diameter, "{review}");
        assert!(result["assumptions"]["paste"].is_null());
        let installed = call(base, "part_create_apply", result["apply"].clone(), 0);
        assert_eq!(installed["result"]["installed"], true, "{installed}");
        let check = call(
            base,
            "library_element",
            json!({"kind":"device","uuid":result["device"]}),
            0,
        );
        let pads = check["result"]["footprints"][0]["pads"].as_array().unwrap();
        assert_eq!(pads.len(), 6);
        for pad in pads {
            assert_eq!(pad["width"], 0.24);
            assert_eq!(pad["stop_mask"], 0.045);
            assert_eq!(pad["solder_paste"], inset);
        }
    }
}

#[test]
fn preview_multiple_parts_preserves_single_reviews_and_optional_pngs() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let mut grid = grid_spec(base);
    grid["reference"] = grid_reference(&grid);
    let mut lands = leaded_spec(&base.join("other"));
    lands["mpn"] = json!("TEST-6B");
    lands["reference"]["mpn"] = json!("TEST-6B");
    let preview = |v: Value| raw_response(base, "ws", "part_create_preview", v, 0);
    let pngs = |v: &Value| {
        v["content"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|x| x["type"] == "image")
            .cloned()
            .collect::<Vec<_>>()
    };
    let specs = [lands.clone(), grid.clone()];
    let batch = preview(json!({"parts":specs,"include_images":true}));
    let shown = &batch["structuredContent"]["result"];
    let mut expected = Vec::new();
    for (i, spec) in specs.iter().enumerate() {
        let single = preview(spec.clone());
        expected.extend(pngs(&single));
        let mut row = single["structuredContent"]["result"].clone();
        let apply = row.as_object_mut().unwrap().remove("apply").unwrap();
        assert_eq!(apply, shown["apply"]["parts"][i]);
        row["image_indices"] = json!([2 * i, 2 * i + 1]);
        assert_eq!(row, shown["parts"][i]);
    }
    assert_eq!(expected.len(), 4);
    assert!(pngs(&batch) == expected);
    let quiet = preview(json!({"parts":specs}));
    assert!(pngs(&quiet).is_empty());
    let result = &quiet["structuredContent"]["result"];
    assert_eq!(result["apply"], shown["apply"]);
    assert_eq!(result["parts"][0]["mpn"], "TEST-6B");
    assert_eq!(
        result["parts"][1]["validation"]["status"],
        "matches_reference"
    );
    assert!(result["parts"][1].get("image_indices").is_none());
    assert!(result["parts"][0].get("images").is_none());
    let mut lite = grid;
    lite["include_images"] = json!(false);
    let reply = preview(lite);
    assert!(pngs(&reply).is_empty());
    assert_eq!(
        reply["structuredContent"]["result"]["apply"],
        result["apply"]["parts"][1]
    );
    let library = base.join("ws/data/libraries/local/CreatedParts.lplib");
    assert!(!library.exists());
    let installed = call(base, "part_create_apply", result["apply"].clone(), 0);
    assert_eq!(installed["result"]["installed"], true, "{installed}");
    for i in 0..2 {
        assert_eq!(
            installed["result"]["parts"][i]["device"],
            result["parts"][i]["device"]
        );
    }
    let existing = call(base, "part_create_preview", json!({"parts":specs}), 0);
    assert_eq!(existing["error"]["kind"], "conflict");
    assert!(
        existing["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("parts[0]")
    );
}

#[test]
fn unchanged_batch_input_rechecks_each_original_at_installation() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let first = grid_spec(base);
    let other = base.join("other");
    let mut second = grid_spec(&other);
    second["mpn"] = json!("TEST-6B");
    let before = call(
        base,
        "part_create_preview",
        json!({"parts":[first,second]}),
        0,
    );
    assert_eq!(before["outcome"], "complete", "{before}");
    let apply = &before["result"]["apply"];
    assert_eq!(apply["parts"].as_array().unwrap().len(), 2);
    pdf(&other.join("project"), "vendor", 3);
    let after = call(base, "part_create_apply", apply.clone(), 0);
    assert_eq!(after["error"]["kind"], "conflict", "{after}");
    assert!(
        after["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("parts[1]")
    );
    assert!(
        !base
            .join("ws/data/libraries/local/CreatedParts.lplib")
            .exists()
    );
}

#[test]
fn batch_preview_never_offers_a_subset_when_evidence_disagrees() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let mut grid = grid_spec(base);
    grid["reference"] = grid_reference(&grid);
    let mut wrong = grid.clone();
    wrong["mpn"] = json!("TEST-6B");
    wrong["reference"]["mpn"] = json!("TEST-6B");
    wrong["signals"][1]["pads"] = json!("C3");
    wrong["signals"][2]["pads"] = json!("A3");
    let reply = call(
        base,
        "part_create_preview",
        json!({"parts":[grid,wrong]}),
        0,
    );
    assert_eq!(reply["outcome"], "partial", "{reply}");
    let result = &reply["result"];
    assert!(result.get("apply").is_none());
    assert_eq!(
        result["parts"][0]["validation"]["status"],
        "matches_reference"
    );
    assert_eq!(result["parts"][1]["validation"]["status"], "differences");
    assert!(
        result["parts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p.get("apply").is_none())
    );
    let duplicate = call(base, "part_create_preview", json!({"parts":[grid,grid]}), 0);
    assert_eq!(duplicate["error"]["kind"], "conflict");
    assert!(
        duplicate["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("parts[1]")
    );
    assert!(
        !base
            .join("ws/data/libraries/local/CreatedParts.lplib")
            .exists()
    );
}

#[test]
fn preview_rejects_mixed_inputs_unreadable_sources_and_unknown_fields() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let spec = grid_spec(base);
    let preview = |v| call(base, "part_create_preview", v, 0);
    let mut mixed = spec.clone();
    mixed["parts"] = json!([spec]);
    let mut unknown = spec.clone();
    unknown["include_image"] = json!(true);
    for args in [
        mixed,
        unknown,
        json!({"parts":[]}),
        json!({"parts":vec![&spec;65]}),
        json!({"mpn":"partial top-level field","parts":[spec]}),
        json!({"directory":"wrong scope","parts":[spec]}),
        json!({"typo":1,"parts":[spec]}),
        json!({"include_images":false}),
    ] {
        let reply = preview(args);
        assert_eq!(reply["error"]["kind"], "invalid_argument", "{reply}");
    }
    let mut broken = spec.clone();
    broken["sha256"] = json!("f".repeat(64));
    let err = preview(json!({"parts":[spec,broken]}));
    assert_eq!(err["error"]["kind"], "conflict", "{err}");
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("parts[1]")
    );
    assert!(
        !base
            .join("ws/data/libraries/local/CreatedParts.lplib")
            .exists()
    );
}

#[test]
fn install_reviewed_devices_in_one_transaction() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let mut spec = grid_spec(base);
    let library = base.join("ws/data/libraries/local/CreatedParts.lplib");
    let review = |spec: Value| {
        let response = call(base, "part_create_preview", spec, 0);
        assert!(response["result"]["apply"].is_object(), "{response}");
        response["result"].clone()
    };
    let a = review(spec.clone());
    spec["mpn"] = json!("TEST-6B");
    let b = review(spec);
    let apply = |args| call(base, "part_create_apply", args, 0);
    let mut stale = b["apply"].clone();
    stale["spec"]["signals"][0]["required"] = json!(false);
    for bad in [stale, a["apply"].clone()] {
        let error = apply(json!({"parts":[a["apply"],bad]}));
        assert_eq!(error["error"]["kind"], "conflict", "{error}");
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .starts_with("parts[1]")
        );
        assert!(!library.exists());
    }
    let mut mixed = a["apply"].clone();
    mixed["parts"] = json!([b["apply"]]);
    for args in [
        mixed,
        json!({"parts":[]}),
        json!({"parts":vec![&a["apply"];65]}),
    ] {
        let error = apply(args);
        assert_eq!(error["outcome"], "failed", "{error}");
        assert!(!library.exists());
    }
    let done = apply(json!({"parts":[b["apply"],a["apply"]]}));
    let results = done["result"]["parts"]
        .as_array()
        .unwrap_or_else(|| panic!("{done}"));
    assert_eq!(results.len(), 2);
    for (row, expected) in results.iter().zip([&b, &a]) {
        assert_eq!(row["installed"], true);
        assert_eq!(row["add_component"]["part"], expected["device"]);
        let opened = call(
            base,
            "library_element",
            json!({"kind":"device","uuid":expected["device"]}),
            0,
        );
        assert_eq!(
            opened["result"]["parts"][0]["mpn"], expected["mpn"],
            "{opened}"
        );
    }
    for kind in ["cmpcat", "pkgcat"] {
        assert_eq!(fs::read_dir(library.join(kind)).unwrap().count(), 1);
    }
}

#[test]
fn existing_device_at_the_end_blocks_the_entire_installation() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let mut spec = grid_spec(base);
    let first = call(base, "part_create_preview", spec.clone(), 0);
    spec["mpn"] = json!("TEST-6B");
    let last = call(base, "part_create_preview", spec, 0);
    let a = &first["result"]["apply"];
    let b = &last["result"]["apply"];
    let installed = call(base, "part_create_apply", b.clone(), 0);
    assert_eq!(installed["result"]["installed"], true);
    let blocked = call(base, "part_create_apply", json!({"parts":[a,b]}), 0);
    assert_eq!(blocked["error"]["kind"], "conflict", "{blocked}");
    let library = base.join("ws/data/libraries/local/CreatedParts.lplib");
    for kind in ["sym", "cmp", "pkg", "dev"] {
        assert_eq!(fs::read_dir(library.join(kind)).unwrap().count(), 1);
    }
    let result = call(base, "part_create_apply", json!({"parts":[a]}), 0);
    assert_eq!(result["result"]["parts"][0]["installed"], true, "{result}");
}

#[test]
fn create_grid_reopens_edits_and_reuses_categories() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let mut spec = grid_spec(base);
    let library = base.join("ws/data/libraries/local/CreatedParts.lplib");
    let review = call(base, "part_create_preview", spec.clone(), 0);
    assert_eq!(
        review["result"]["mapping"],
        json!({
            "A1":"VDD","A2":"VDD","A3":"IO","C1":"VDD","C2":"VDD","C3":"GND"
        }),
        "{review}"
    );
    assert!(!library.exists());
    let apply = &review["result"]["apply"];
    let saved = call(base, "part_create_apply", apply.clone(), 0);
    let id = &review["result"]["device"];
    assert_eq!(saved["result"]["add_component"]["part"], *id, "{saved}");
    let get = || {
        call(
            base,
            "library_element",
            json!({"uuid":id,"kind":"device"}),
            0,
        )
    };
    let opened = get();
    let pads = opened["result"]["footprints"][0]["pads"]
        .as_array()
        .unwrap();
    assert_eq!(pads.len(), 6);
    assert_eq!(pads[0]["name"], "A1");
    assert_eq!(pads[0]["position"], json!({"x":-0.5,"y":0.25}));
    assert_eq!(pads[5]["position"], json!({"x":0.5,"y":-0.25}));
    for p in pads {
        assert_eq!(p["function"], "bga");
        assert_eq!(p["corner_radius_ratio"], 1.0);
        assert_eq!(p["width"], 0.24);
        assert_eq!(p["height"], 0.24);
        assert_eq!(p["stop_mask"], 0.045);
        assert_eq!(p["solder_paste"], "auto");
    }
    let edit = call(
        base,
        "library_edit_preview",
        json!({"device":id,"pads":{"A1":{"stop_mask":0.04}}}),
        0,
    );
    let edited = call(
        base,
        "library_edit_apply",
        edit["result"]["apply"].clone(),
        0,
    );
    assert_eq!(edited["result"]["applied"], true, "{edit} {edited}");
    assert_eq!(
        call(base, "part_create_apply", apply.clone(), 0)["error"]["kind"],
        "conflict"
    );
    spec["mpn"] = json!("TEST-6B");
    let second = call(base, "part_create_preview", spec, 0);
    let added = call(
        base,
        "part_create_apply",
        second["result"]["apply"].clone(),
        0,
    );
    assert_eq!(added["result"]["installed"], true, "{second} {added}");
    assert_eq!(
        get()["result"]["footprints"][0]["pads"][0]["stop_mask"],
        0.04
    );
    for kind in ["cmpcat", "pkgcat"] {
        assert_eq!(fs::read_dir(library.join(kind)).unwrap().count(), 1);
    }
}

#[test]
fn isolated_ball_keeps_copper_and_missing_site_stays_empty() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let mut spec = grid_spec(base);
    spec["grid"]["omitted"] = json!("A1");
    spec["no_connect"] = json!("C1");
    spec["signals"][0]["pads"] = json!("A2,C2");
    for (field, invalid) in [
        ("/grid/omitted", "C1"),
        ("/grid/omitted", "A1,A1"),
        ("/grid/omitted", "A1:A2"),
        ("/no_connect", "C1,C1"),
        ("/no_connect", "C1:A1"),
        ("/no_connect", "A1"),
        ("/no_connect", "C1,C3"),
        ("/no_connect", "C1,A1"),
    ] {
        let mut bad = spec.clone();
        *bad.pointer_mut(field).unwrap() = json!(invalid);
        let got = call(base, "part_create_preview", bad, 0);
        assert_eq!(got["outcome"], "failed", "{field} {invalid} {got}");
    }
    let review = call(base, "part_create_preview", spec.clone(), 0);
    let mapping = json!({"A2":"VDD","A3":"IO","C1":null,"C2":"VDD","C3":"GND"});
    assert_eq!(review["result"]["mapping"], mapping, "{review}");
    assert_eq!(review["result"]["no_connect"], json!(["C1"]));
    assert_eq!(review["result"]["ball_count"], 5);
    assert_eq!(review["result"]["signal_count"], 3);
    let saved = call(
        base,
        "part_create_apply",
        review["result"]["apply"].clone(),
        0,
    );
    assert_eq!(saved["result"]["installed"], true, "{saved}");
    let verified = call(
        base,
        "part_validate",
        json!({
            "directory":spec["directory"], "device":saved["result"]["device"],
            "reference":{
                "mpn":spec["mpn"], "document":"vendor", "sha256":spec["sha256"],
                "variant":"WLCSP-6","pin_pages":[1],"pins":mapping,
                "land_pattern":{"page":2,"rotation_deg":0,"tolerance_mm":0.0,"pads":{
                    "A2":[0.0,0.25,0.24,0.24],"A3":[0.5,0.25,0.24,0.24],
                    "C1":[-0.5,-0.25,0.24,0.24],"C2":[0,-0.25,0.24,0.24],"C3":[0.5,-0.25,0.24,0.24]
                }}
            }
        }),
        0,
    );
    assert_eq!(
        verified["result"]["status"], "matches_reference",
        "{verified}"
    );
    assert_eq!(verified["result"]["pins"]["package"], 5);
}

#[test]
fn part_aliases_reuse_nondefault_catalog_and_index_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    pdf(base, "series", 1);
    fs::create_dir_all(base.join("docs/ocr/custom")).unwrap();
    fs::write(
        base.join("docs/ocr/custom/reviewed.md"),
        "# Page 1\nOriginal text\n",
    )
    .unwrap();
    fs::write(
        base.join("catalog.md"),
        "| SERIES | [PDF](docs/datasheets/series.pdf) | [OCR](docs/ocr/custom/reviewed.md) |\n",
    )
    .unwrap();
    let first = call(
        base,
        "docs_sync",
        json!({
            "directory":base,"catalog":"catalog.md","documents":[{"id":"reviewed","parts":["SERIES-R"]}]
        }),
        0,
    );
    assert_eq!(first["result"]["documents"], 1, "{first}");
    assert_eq!(first["result"]["stats"]["ready"], 1, "{first}");
    let later = call(
        base,
        "docs_sync",
        json!({
            "directory":base,"documents":[{"id":"reviewed","parts":["SERIES-T"]}]
        }),
        0,
    );
    assert_eq!(later["result"]["stats"]["reused"], 1, "{later}");
    for name in ["SERIES", "SERIES-R", "SERIES-T"] {
        let q = call(
            base,
            "docs_query",
            json!({"directory":base,"part":name,"query":"original text"}),
            0,
        );
        assert_eq!(q["result"]["total"], 1, "{q}");
    }
    let before = fs::read(base.join("docs/index.json")).unwrap();
    for field in ["pdf", "ocr"] {
        let changed = call(
            base,
            "docs_sync",
            json!({"directory":base,"documents":[{
                "id":"reviewed", (field): if field=="pdf" {"datasheets/override.pdf"} else {"ocr/override.md"}
            }]}),
            0,
        );
        assert_eq!(changed["error"]["kind"], "conflict", "{changed}");
    }
    assert_eq!(fs::read(base.join("docs/index.json")).unwrap(), before);
}

fn grid_reference(spec: &Value) -> Value {
    json!({
        "mpn":"TEST-6","document":"vendor","sha256":spec["sha256"],"variant":"WLCSP-6",
        "pin_pages":[1],"pins":{"A1":"VDD","A2":"VDD","A3":"IO","C1":"VDD","C2":"VDD","C3":"GND"},
        "land_pattern":{"page":2,"rotation_deg":0,"tolerance_mm":0.001,"pads":{
            "A1":[-0.5,0.25,0.24,0.24],"A2":[0,0.25,0.24,0.24],"A3":[0.5,0.25,0.24,0.24],
            "C1":[-0.5,-0.25,0.24,0.24],"C2":[0,-0.25,0.24,0.24],"C3":[0.5,-0.25,0.24,0.24]
        }}
    })
}

#[test]
fn validate_replays_saved_references_together_and_keeps_errors_in_order() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let spec = grid_spec(base);
    let mut other = spec.clone();
    other["mpn"] = json!("TEST-6B");
    let new_part = |spec| call(base, "part_create_preview", spec, 0)["result"].clone();
    let (a, b) = (new_part(spec.clone()), new_part(other));
    let installed = call(
        base,
        "part_create_apply",
        json!({"parts":[a["apply"],b["apply"]]}),
        0,
    );
    assert_eq!(installed["outcome"], "complete", "{installed}");
    let check = |mut args: Value| {
        args["directory"] = spec["directory"].clone();
        call(base, "part_validate", args, 0)
    };
    let reference = grid_reference(&spec);
    let one = check(json!({"device":a["device"],"reference":reference,"save_reference":true}));
    assert_eq!(one["result"]["status"], "matches_reference", "{one}");
    let selected = json!({"device":a["device"],"footprint":one["result"]["footprint"]});
    let good = check(json!({"devices":[selected]}));
    assert_eq!(good["outcome"], "complete", "{good}");
    assert_eq!(good["result"]["total"], 1);
    assert_eq!(good["result"]["results"][0], one["result"]);
    let missing = "00000000-0000-4000-8000-000000000000";
    let args = json!({"devices":[b["device"],missing,a["device"]]});
    let mixed = check(args.clone());
    assert_eq!(mixed["outcome"], "partial", "{mixed}");
    assert_eq!(
        mixed["result"]["counts"],
        json!({"matches_reference":1,"failed":1,"needs_reference":1})
    );
    let rows = &mixed["result"]["results"];
    assert_eq!(rows[0]["device"], b["device"]);
    assert_eq!(rows[0]["status"], "needs_reference");
    assert_eq!(rows[0]["documents"][0]["document"], "vendor");
    assert_eq!(rows[1]["device"], missing);
    assert_eq!(rows[1]["error"]["kind"], "not_found");
    assert_eq!(rows[2], one["result"]);
    for bad in [
        json!({"devices":[]}),
        json!({"devices":vec![missing;65]}),
        json!({"devices":[a["device"],selected]}),
        json!({"devices":[a["device"],"malformed"]}),
        json!({"devices":[a["device"]],"device":b["device"]}),
        json!({"devices":[a["device"]],"footprint":missing}),
        json!({"devices":[b["device"]],"reference":reference}),
        json!({"devices":[b["device"]],"save_reference":true}),
    ] {
        let rejected = check(bad);
        assert_eq!(rejected["error"]["kind"], "invalid_argument", "{rejected}");
    }
    let docs = base.join("project/docs");
    fs::write(docs.join("datasheets/vendor.pdf"), b"unreviewed revision").unwrap();
    let stale = check(args);
    assert_eq!(stale["outcome"], "partial", "{stale}");
    assert_eq!(
        stale["result"]["counts"],
        json!({"needs_reference":1,"failed":2})
    );
    assert_eq!(stale["result"]["results"][2]["error"]["kind"], "conflict");
    assert_eq!(fs::read_dir(docs.join("analysis")).unwrap().count(), 1);
}

#[test]
fn validate_keeps_per_device_evidence_only_when_requested_and_preserves_conflicts() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let spec = grid_spec(base);
    let mut second = spec.clone();
    second["mpn"] = json!("TEST-6B");
    let new_part = |spec| call(base, "part_create_preview", spec, 0)["result"].clone();
    let (a, b) = (new_part(spec.clone()), new_part(second));
    let installed = call(
        base,
        "part_create_apply",
        json!({"parts":[a["apply"],b["apply"]]}),
        0,
    );
    assert_eq!(installed["outcome"], "complete", "{installed}");
    let directory = base.join("project");
    let docs = directory.join("docs");
    let check = |rows: Value, save: bool| {
        call(
            base,
            "part_validate",
            json!({
                "directory":directory, "devices":rows,"save_reference":save
            }),
            0,
        )
    };
    let a_ref = json!({"device":a["device"],"reference":grid_reference(&spec)});
    let mut b_ref = json!({"device":b["device"],"reference":grid_reference(&spec)});
    b_ref["reference"]["mpn"] = json!("TEST-6B");
    let first = check(json!([b_ref, a_ref]), false);
    assert_eq!(first["outcome"], "complete", "{first}");
    let results = &first["result"]["results"];
    assert_eq!(results[0]["device"], b["device"]);
    assert_eq!(results[1]["device"], a["device"]);
    assert!(first["result"].get("saved_references").is_none());
    let path = |i: usize| docs.join(results[i]["reference_path"].as_str().unwrap());
    assert!(!path(0).exists() && !path(1).exists());
    b_ref["footprint"] = results[0]["footprint"].clone();

    // The entire selector list must be unambiguous before a write is possible.
    for bad in [
        json!([a_ref, a["device"]]),
        json!([a_ref, {"device":"bad","reference":grid_reference(&spec)}]),
        json!([a_ref, {"device":b["device"],"footprint":b_ref["footprint"],"reference":{}}]),
        json!([a_ref, {"device":b["device"],"footprint":b_ref["footprint"],"save_reference":true}]),
    ] {
        let rejected = check(bad, true);
        assert!(rejected.get("result").is_none(), "{rejected}");
        assert!(!path(0).exists() && !path(1).exists());
    }

    let mut stale = b_ref.clone();
    stale["reference"]["sha256"] = json!("0".repeat(64));
    let partial = check(json!([stale, a_ref]), true);
    assert_eq!(
        partial["result"]["counts"],
        json!({"failed":1,"matches_reference":1}),
        "{partial}"
    );
    assert_eq!(partial["result"]["results"][0]["error"]["kind"], "conflict");
    assert_eq!(
        partial["result"]["saved_references"],
        json!([results[1]["reference_path"]])
    );
    assert!(!path(0).exists());
    let saved_a = fs::read(path(1)).unwrap();
    let mixed = check(json!([b_ref, a["device"]]), true);
    assert_eq!(mixed["outcome"], "complete", "{mixed}");
    assert_eq!(mixed["result"]["results"], *results);
    assert_eq!(
        mixed["result"]["saved_references"],
        json!([results[0]["reference_path"]])
    );
    let saved_b = fs::read(path(0)).unwrap();

    let mut changed = a_ref.clone();
    changed["reference"]["notes"] = json!("A different transcription.");
    let refused = check(json!([changed, b_ref]), true);
    assert_eq!(refused["result"]["results"][0]["error"]["kind"], "conflict");
    assert_eq!(
        refused["result"]["saved_references"],
        json!([results[0]["reference_path"]])
    );
    let again = check(json!([b_ref, a_ref]), true);
    assert_eq!(
        again["result"]["saved_references"],
        json!([results[0]["reference_path"], results[1]["reference_path"]])
    );
    assert_eq!(check(json!([b["device"], a["device"]]), false), first);
    assert_eq!(fs::read(path(1)).unwrap(), saved_a);
    assert_eq!(fs::read(path(0)).unwrap(), saved_b);
    assert_eq!(fs::read_dir(docs.join("analysis")).unwrap().count(), 2);
}

#[test]
fn preview_checks_native_mapping_against_an_independent_reference_before_writing() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let mut spec = grid_spec(base);
    spec["reference"] = grid_reference(&spec);
    let mut swapped = spec.clone();
    swapped["signals"][1]["pads"] = json!("C3");
    swapped["signals"][2]["pads"] = json!("A3");
    let bad = call(base, "part_create_preview", swapped, 0);
    assert_eq!(bad["outcome"], "partial", "{bad}");
    assert_eq!(bad["result"]["validation"]["status"], "differences");
    assert_eq!(bad["result"]["validation"]["pins"]["matched"], 4);
    assert_eq!(
        bad["result"]["validation"]["differences"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(bad["result"]["apply"].is_null());
    let mut missing = spec.clone();
    missing["reference"]["land_pattern"]["pads"]
        .as_object_mut()
        .unwrap()
        .remove("A3");
    let incomplete = call(base, "part_create_preview", missing, 0);
    assert_eq!(
        incomplete["result"]["validation"]["status"], "incomplete",
        "{incomplete}"
    );
    assert!(incomplete["result"]["apply"].is_null());
    let mut changed = spec.clone();
    changed["reference"]["variant"] = json!("WLCSP-7");
    assert_eq!(
        call(base, "part_create_preview", changed, 0)["error"]["kind"],
        "conflict"
    );
    let good = call(base, "part_create_preview", spec, 0);
    assert_eq!(
        good["result"]["validation"]["status"], "matches_reference",
        "{good}"
    );
    let apply = &good["result"]["apply"];
    let mut stripped = apply.clone();
    stripped["spec"]
        .as_object_mut()
        .unwrap()
        .remove("reference");
    assert_eq!(
        call(base, "part_create_apply", stripped, 0)["error"]["kind"],
        "conflict"
    );
    assert!(
        !base
            .join("ws/data/libraries/local/CreatedParts.lplib")
            .exists()
    );
    let saved = call(base, "part_create_apply", apply.clone(), 0);
    assert_eq!(saved["result"]["installed"], true, "{saved}");
    assert_eq!(saved["result"]["validation"], good["result"]["validation"]);
}

#[test]
fn separate_package_drawing_uses_its_own_page_count_hash_and_part_binding() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let mut spec = grid_spec(base);
    let root = base.join("project");
    pdf(&root, "drawing", 3);
    let sync = |part| {
        call(
            base,
            "docs_sync",
            json!({
                "directory":root,"documents":[{"id":"drawing","pdf":"datasheets/drawing.pdf","parts":[part]}]
            }),
            0,
        )
    };
    assert_eq!(sync("OTHER")["result"]["documents"], 1);
    let index: Value =
        serde_json::from_slice(&fs::read(root.join("docs/index.json")).unwrap()).unwrap();
    spec["reference"] = json!({
        "mpn":"TEST-6","document":"vendor","sha256":spec["sha256"],"variant":"WLCSP-6",
        "pin_pages":[1],"pins":{"A1":"VDD","A2":"VDD","A3":"IO","C1":"VDD","C2":"VDD","C3":"GND"},
        "land_pattern":{"document":"drawing","sha256":index["documents"]["drawing"]["sha256"],
          "page":3,"rotation_deg":0,"tolerance_mm":0.0,"pads":{
            "A1":[-0.5,0.25,0.24,0.24],"A2":[0,0.25,0.24,0.24],"A3":[0.5,0.25,0.24,0.24],
            "C1":[-0.5,-0.25,0.24,0.24],"C2":[0,-0.25,0.24,0.24],"C3":[0.5,-0.25,0.24,0.24]
        }}
    });
    let preview = |v| call(base, "part_create_preview", v, 0);
    let unbound = preview(spec.clone());
    assert_eq!(
        unbound["result"]["validation"]["unchecked"][0]["kind"], "no_exact_drawing_binding",
        "{unbound}"
    );
    assert!(unbound["result"]["apply"].is_null());
    sync("TEST-6");
    for (field, bad) in [
        ("document", Value::Null),
        ("sha256", Value::Null),
        ("page", json!(4)),
    ] {
        let mut wrong = spec.clone();
        wrong["reference"]["land_pattern"][field] = bad;
        assert_eq!(preview(wrong)["outcome"], "failed");
    }
    let review = preview(spec);
    let result = &review["result"]["validation"];
    assert_eq!(result["status"], "matches_reference", "{review}");
    assert_eq!(result["copper"]["document"], "drawing");
    assert_eq!(result["copper"]["page"], 3);
    pdf(&root, "drawing", 4);
    let apply = call(
        base,
        "part_create_apply",
        review["result"]["apply"].clone(),
        0,
    );
    assert_eq!(apply["error"]["kind"], "conflict", "{apply}");
    assert!(
        !base
            .join("ws/data/libraries/local/CreatedParts.lplib")
            .exists()
    );
}

fn leaded_spec(base: &Path) -> Value {
    let mut spec = grid_spec(base);
    spec.as_object_mut().unwrap().remove("grid");
    spec["variant"] = json!("Test-4");
    spec["prefix"] = json!("D");
    spec["signals"] = json!([
        {"name":"A","pads":"1","side":"left","role":"input","required":true},
        {"name":"K","pads":"2,EP","side":"right","role":"passive","required":true}
    ]);
    spec["no_connect"] = json!("3");
    spec["footprint"] = json!({
        "body_mm":[4,4],"marker_mm":[-3,1],
        "lands":[
            {"pads":"1:3","at_mm":[-2,1],"step_mm":[0,-1],"size_mm":[1,0.5],"radius_mm":0.05,"mask_margin_mm":0.05,"paste":0.025},
            {"pads":"EP","at_mm":[0.5,1],"size_mm":[1.6,1.6],"thermal":true,"mask_margin_mm":0.04,
             "paste":{"columns":2,"rows":2,"pitch_mm":[0.8,0.8],"size_mm":[0.7,0.7],"radius_mm":0.05}},
            {"pads":"EP","at_mm":[0.5,-1],"size_mm":[1.6,1.6],"thermal":true,"mask_margin_mm":0.04,"paste":0}
        ]
    });
    spec["reference"] = json!({
        "mpn":"TEST-6","document":"vendor","sha256":spec["sha256"],"variant":"Test-4",
        "pin_pages":[1],"pins":{"1":"A","2":"K","3":null,"EP":"K"},
        "land_pattern":{"page":2,"rotation_deg":90,"tolerance_mm":0.0,"pads":{
            "1":[-1,-2,0.5,1],"2":[0,-2,0.5,1],"3":[1,-2,0.5,1],
            "EP":[[1,0.5,1.6,1.6],[-1,0.5,1.6,1.6]]
        }}
    });
    spec
}

#[test]
fn land_rows_preserve_split_pad_stencil_and_review_after_installation() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let spec = leaded_spec(base);
    let review = call(base, "part_create_preview", spec.clone(), 0);
    let result = &review["result"];
    assert_eq!(
        result["validation"]["status"], "matches_reference",
        "{review}"
    );
    assert_eq!(result["mapping"], spec["reference"]["pins"]);
    assert_eq!(result["pad_count"], 4);
    assert_eq!(result["physical_pad_count"], 5);
    assert_eq!(result["stencil_window_count"], 4);
    let apply = call(base, "part_create_apply", result["apply"].clone(), 0);
    assert_eq!(apply["result"]["installed"], true, "{apply}");
    let id = &result["device"];
    let reopened = call(
        base,
        "library_element",
        json!({"kind":"device","uuid":id}),
        0,
    );
    let fp = &reopened["result"]["footprints"][0];
    let pads = fp["pads"].as_array().unwrap();
    assert_eq!(pads.len(), 5);
    assert_eq!(pads[0]["corner_radius_ratio"], 0.2);
    assert_eq!(pads[0]["solder_paste"], 0.025);
    assert_eq!(pads[2]["position"]["y"], -1.0);
    assert_eq!(pads[3]["function"], "thermal");
    assert_eq!(pads[3]["solder_paste"], "off");
    assert_eq!(pads[4]["solder_paste"], 0.0);
    let stencil = fp["mask_polygons"].as_array().unwrap();
    assert_eq!(stencil.len(), 4);
    for window in stencil {
        assert_eq!(window["layer"], "top_solder_paste");
        assert_eq!(window["filled"], true);
        assert_eq!(window["line_width"], 0.0);
        assert_eq!(window["path"][1]["arc_deg"], -90.0);
    }
    assert_eq!(stencil[0]["path"][0]["x"], -0.2);
    assert_eq!(stencil[0]["path"][0]["y"], 1.75);
    let mut args = json!({"directory":spec["directory"],"device":id,"reference":spec["reference"]});
    let ok = call(base, "part_validate", args.clone(), 0);
    assert_eq!(ok["result"]["copper"]["checked"], 4);
    assert_eq!(ok["result"]["copper"]["sites"], 5);
    assert_eq!(ok["result"]["status"], "matches_reference");
    args["reference"]["land_pattern"]["pads"]["EP"][0][0] = json!(1.001);
    let changed = call(base, "part_validate", args.clone(), 0);
    assert_eq!(changed["result"]["differences"][0]["kind"], "split_copper");
    assert!(changed["result"]["library_edit_preview"].is_null());
    args["reference"]["land_pattern"]["pads"]["EP"] = json!([1, 0.5, 1.6, 1.6]);
    let incomplete = call(base, "part_validate", args, 0);
    assert_eq!(incomplete["result"]["status"], "incomplete");
    assert_eq!(
        incomplete["result"]["unchecked"][0]["kind"],
        "multiple_physical_pads"
    );
}

#[test]
fn joined_terminal_is_one_custom_pad_with_separate_paste_and_exact_outline() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let mut spec = leaded_spec(base);
    spec["footprint"]["join"] = json!(["EP"]);
    spec["footprint"]["lands"][2] = json!({
        "pads":"EP,EP","at_mm":[0.,-0.1],"radius_mm":0,"step_mm":[1,0],"size_mm":[0.4,0.6],
        "mask_margin_mm":0.04,"paste":0.01
    });
    // The part is rotated by +90 degrees into drawing axes. Supply the
    // independently dimensioned rectangles in a different order.
    spec["reference"]["land_pattern"]["pads"]["EP"] =
        json!([[0.1, 1, 0.6, 0.4], [-1, 0.5, 1.6, 1.6], [0.1, 0, 0.6, 0.4]]);
    for (path, bad) in [
        ("/footprint/join", json!(["EP", "EP"])),
        ("/footprint/join", json!(["1"])),
        ("/footprint/join", json!(["OTHER"])),
        ("/footprint/lands/2/at_mm", json!([0, -0.100001])),
        ("/footprint/lands/2/paste", json!("auto")),
        ("/footprint/lands/2/radius_mm", json!(0.02)),
        ("/footprint/lands/2/mask_margin_mm", json!(0.05)),
    ] {
        let mut wrong = spec.clone();
        *wrong.pointer_mut(path).unwrap() = bad;
        let ans = call(base, "part_create_preview", wrong, 0);
        assert_eq!(ans["outcome"], "failed", "{path}: {ans}");
    }
    let mut wrong = spec.clone();
    // The bounding box is unchanged. Moving a tab must still block install.
    wrong["reference"]["land_pattern"]["pads"]["EP"][0][1] = json!(1.001);
    let bad = call(base, "part_create_preview", wrong, 0);
    assert_eq!(
        bad["result"]["validation"]["differences"][0]["kind"], "joined_copper",
        "{bad}"
    );
    assert!(bad["result"]["apply"].is_null());
    let review = call(base, "part_create_preview", spec.clone(), 0);
    let r = &review["result"];
    assert_eq!(r["physical_pad_count"], 4, "{review}");
    assert_eq!(r["stencil_window_count"], 6);
    assert_eq!(r["validation"]["status"], "matches_reference", "{review}");
    let applied = call(base, "part_create_apply", r["apply"].clone(), 0);
    assert_eq!(applied["result"]["installed"], true, "{applied}");
    let opened = call(
        base,
        "library_element",
        json!({"uuid":r["device"],"kind":"device"}),
        0,
    );
    let fp = &opened["result"]["footprints"][0];
    let pad = &fp["pads"][3];
    assert_eq!(pad["name"], "EP");
    assert_eq!(pad["shape"], "custom");
    assert_eq!(pad["position"], json!({"x":0.5,"y":1.0}));
    assert_eq!(pad["custom_outline"].as_array().unwrap().len(), 12);
    assert_eq!(pad["solder_paste"], "off");
    assert_eq!(fp["mask_polygons"].as_array().unwrap().len(), 6);
    let check = call(
        base,
        "part_validate",
        json!({
            "device":r["device"],"directory":spec["directory"],"reference":spec["reference"]
        }),
        0,
    );
    assert_eq!(check["result"]["status"], "matches_reference", "{check}");
    assert_eq!(check["result"]["copper"]["sites"], 4);
    assert_eq!(
        check["result"]["copper"]["exact_joined_outlines"],
        json!(["EP"])
    );
}

#[test]
fn leaded_creation_rejects_bad_rows_or_apertures_and_blocks_mismatches() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let spec = leaded_spec(base);
    for (path, value) in [
        ("/footprint", Value::Null),
        ("/footprint/lands/0/step_mm", json!([0, 0])),
        ("/footprint/lands/0/step_mm", json!([0, -0.5])),
        ("/footprint/lands/0/pads", json!("1:4294967295")),
        ("/footprint/lands/0/pads", json!("3:1")),
        ("/footprint/lands/0/pads", json!("1:03")),
        ("/footprint/lands/0/radius_mm", json!(0.26)),
        ("/footprint/lands/0/mask_margin_mm", json!(-0.25)),
        ("/footprint/lands/0/paste", json!(0.25)),
        ("/footprint/lands/1/paste/columns", json!(4294967295u32)),
        ("/footprint/lands/1/paste/rows", json!(0)),
        ("/footprint/lands/1/paste/pitch_mm", json!([0.7, 0.8])),
        ("/footprint/lands/1/paste/size_mm", json!([0.7, 0.95])),
        ("/footprint/lands/2/at_mm", json!([0.5, 1])),
        ("/footprint/marker_mm", json!([-2, 1])),
        ("/signals/1/pads", json!("2,1,EP")),
        ("/signals/1/pads", json!("EP")),
        ("/signals/1/pads", json!("2,EP,3")),
        ("/signals/1/pads", json!("2,EP,9")),
        ("/prefix", json!("Q1")),
    ] {
        let mut bad = spec.clone();
        *bad.pointer_mut(path).unwrap() = value;
        let got = call(base, "part_create_preview", bad, 0);
        assert_eq!(got["outcome"], "failed", "{path} {got}");
    }
    let mut both = spec.clone();
    both["grid"] = grid_spec(base)["grid"].clone();
    assert_eq!(
        call(base, "part_create_preview", both, 0)["outcome"],
        "failed"
    );
    let mut missing = spec;
    missing["footprint"]["lands"].as_array_mut().unwrap().pop();
    let review = call(base, "part_create_preview", missing, 0);
    assert_eq!(
        review["result"]["validation"]["status"], "differences",
        "{review}"
    );
    assert!(review["result"]["apply"].is_null());
    assert!(
        !base
            .join("ws/data/libraries/local/CreatedParts.lplib")
            .exists()
    );
}

#[test]
fn centered_plated_drills_need_clearance_and_no_stencil() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let mut spec = leaded_spec(base);
    spec.as_object_mut().unwrap().remove("reference");
    spec["footprint"]["lands"][0]["hole_mm"] = json!(0.3);
    assert_eq!(
        call(base, "part_create_preview", spec.clone(), 0)["outcome"],
        "failed"
    );
    spec["footprint"]["lands"][0]["paste"] = json!("off");
    let mut too_big = spec.clone();
    too_big["footprint"]["lands"][0]["hole_mm"] = json!(0.5);
    assert_eq!(
        call(base, "part_create_preview", too_big, 0)["outcome"],
        "failed"
    );
    let review = call(base, "part_create_preview", spec, 0);
    let saved = call(
        base,
        "part_create_apply",
        review["result"]["apply"].clone(),
        0,
    );
    assert_eq!(saved["result"]["installed"], true, "{review} {saved}");
    let opened = call(
        base,
        "library_element",
        json!({"kind":"device","uuid":saved["result"]["device"]}),
        0,
    );
    let pad = &opened["result"]["footprints"][0]["pads"][1];
    assert_eq!(pad["tht"], true);
    assert_eq!(pad["drill"], 0.3);
    assert_eq!(pad["holes"][0]["slot"], false);
    assert_eq!(pad["solder_paste"], "off");
}

#[test]
fn rectangular_thermal_mask_and_single_stencil_remain_editable() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let mut spec = leaded_spec(base);
    spec.as_object_mut().unwrap().remove("reference");
    spec["footprint"]["lands"].as_array_mut().unwrap().pop();
    spec["footprint"]["lands"][1] = json!({
        "pads":"EP","at_mm":[0.5,0],"size_mm":[2.0,3.8],"thermal":true,
        "mask_mm":[1.8,2.4],
        "paste":{"columns":1,"rows":1,"pitch_mm":[0,0],"size_mm":[1.8,2.4]}
    });
    let mut both = spec.clone();
    both["footprint"]["lands"][1]["mask_margin_mm"] = json!(0.05);
    assert_eq!(
        call(base, "part_create_preview", both, 0)["outcome"],
        "failed"
    );
    let mut closed = spec.clone();
    closed["footprint"]["lands"][1]["mask_mm"] = json!([1.8, 1.8]);
    assert_eq!(
        call(base, "part_create_preview", closed, 0)["outcome"],
        "failed"
    );
    let review = call(base, "part_create_preview", spec, 0);
    assert_eq!(review["result"]["mask_window_count"], 1, "{review}");
    let saved = call(
        base,
        "part_create_apply",
        review["result"]["apply"].clone(),
        0,
    );
    assert_eq!(saved["result"]["installed"], true, "{saved}");
    let id = &saved["result"]["device"];
    let open = || {
        call(
            base,
            "library_element",
            json!({"kind":"device","uuid":id}),
            0,
        )
    };
    let reopened = open();
    let fp = &reopened["result"]["footprints"][0];
    assert_eq!(fp["pads"][3]["stop_mask"], -0.7);
    assert_eq!(fp["pads"][3]["solder_paste"], "off");
    let paths = fp["mask_polygons"].as_array().unwrap();
    assert_eq!(paths.len(), 2);
    for p in paths {
        assert_eq!(p["path"][0]["x"], -0.4);
        assert_eq!(p["path"][0]["y"], 1.2);
        assert_eq!(p["path"][2]["x"], 1.4);
        assert_eq!(p["path"][2]["y"], -1.2);
    }
    let edit = |patch| {
        call(
            base,
            "library_edit_preview",
            json!({"device":id,"pads":{"EP":patch}}),
            0,
        )
    };
    assert_eq!(edit(json!({"width":2.1}))["outcome"], "failed");
    let same = edit(
        json!({"stop_mask":{"width":1.8,"height":2.4},"solder_paste":{"width":1.8,"height":2.4}}),
    );
    assert_eq!(same["result"]["changes"], json!([]), "{same}");
    let reset = edit(json!({"stop_mask":0.04,"solder_paste":0.0}));
    assert!(reset["result"]["independent_aperture_artwork"].is_null());
    let edited = call(
        base,
        "library_edit_apply",
        reset["result"]["apply"].clone(),
        0,
    );
    assert_eq!(edited["result"]["applied"], true, "{edited}");
    let final_fp = &open()["result"]["footprints"][0];
    assert_eq!(final_fp["mask_polygons"], json!([]));
    assert_eq!(final_fp["pads"][3]["stop_mask"], 0.04);
}

#[test]
fn vector_template_reuses_pin_geometry_and_requires_an_exact_signal_map() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let mut spec = grid_spec(base);
    let source = call(base, "part_create_preview", spec.clone(), 0);
    let source_id = &source["result"]["symbol"];
    let saved = call(
        base,
        "part_create_apply",
        source["result"]["apply"].clone(),
        0,
    );
    assert_eq!(saved["result"]["installed"], true);
    spec["mpn"] = json!("TEST-6B");
    spec["signals"][0]["name"] = json!("P");
    spec["symbol_template"] = json!({"symbol":source_id,"pins":{"P":"VDD","IO":"IO","GND":"GND"}});
    for pins in [
        json!({"P":"VDD","IO":"IO"}),
        json!({"P":"VDD","IO":"IO","GND":"IO"}),
        json!({"P":"VDD","IO":"IO","GND":"GND","X":"X"}),
        json!({"P":"VCC","IO":"IO","GND":"GND"}),
        json!({"Q":"VDD","IO":"IO","GND":"GND"}),
    ] {
        let mut bad = spec.clone();
        bad["symbol_template"]["pins"] = pins;
        assert_eq!(
            call(base, "part_create_preview", bad, 0)["outcome"],
            "failed"
        );
    }
    let review = call(base, "part_create_preview", spec, 0);
    let result = &review["result"];
    assert_eq!(result["symbol_template"]["uuid"], *source_id, "{review}");
    assert_eq!(
        result["symbol_template"]["sha256"].as_str().unwrap().len(),
        64
    );
    assert_ne!(result["symbol"], *source_id);
    assert_eq!(result["mapping"]["A1"], "P");
    let mut changed = result["apply"].clone();
    changed["spec"]["symbol_template"]["pins"] = json!({"P":"IO","IO":"VDD","GND":"GND"});
    assert_eq!(
        call(base, "part_create_apply", changed, 0)["error"]["kind"],
        "conflict"
    );
    let saved = call(base, "part_create_apply", result["apply"].clone(), 0);
    assert_eq!(saved["result"]["installed"], true, "{saved}");
    let read =
        |id: &Value, kind: &str| call(base, "library_element", json!({"uuid":id,"kind":kind}), 0);
    let source_symbol = read(source_id, "symbol");
    let generated = read(&result["symbol"], "symbol");
    for i in 0..3 {
        let a = &source_symbol["result"]["pins"][i];
        let b = &generated["result"]["pins"][i];
        assert_ne!(a["uuid"], b["uuid"]);
        for k in ["name", "rotation", "position", "length"] {
            assert_eq!(a[k], b[k]);
        }
    }
    let component = read(&result["component"], "component");
    let pins = &component["result"]["symbol_variants"][0]["gates"][0]["pins"];
    let mapping = pins
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["pin_name"] == "VDD")
        .unwrap();
    assert_eq!(mapping["signal_name"], "P");
    assert_eq!(mapping["display"], "none");
}
