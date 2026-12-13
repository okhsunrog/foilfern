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

fn call(base: &Path, tool: &str, args: Value, budget: u32) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"))
        .env("MISTRAL_API_KEY", "fake")
        .env("FOILFERN_DOCS_OCR_MAX_PAGES", budget.to_string())
        .env("FOILFERN_MISTRAL_OCR", base.join("fake-ocr"))
        .env("FIXTURE", base)
        .arg("--workspace")
        .arg(base.join("ws"))
        .args(["call", tool, &args.to_string()])
        .output()
        .unwrap();
    let record: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&output.stderr)));
    record["response"]["structuredContent"].clone()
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
