//! Public CLI controls for local document extraction. Poppler stubs test
//! command selection and page ownership without external tools or a network.
use super::docs::call;
use serde_json::json;
use std::fs;
#[cfg(unix)]
use {
    super::docs::{call_in, pdf},
    std::path::Path,
};

#[cfg(unix)]
fn fake_extractors(base: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    let bin = base.join("bin");
    fs::create_dir_all(&bin).unwrap();
    fs::write(base.join("layer"), text).unwrap();
    image::RgbImage::new(4, 4)
        .save(base.join("render.png"))
        .unwrap();
    for (binary, body) in [
        (
            "bin/pdftotext",
            r#"
test -z "${MISTRAL_API_KEY+x}" && test -s "$6" && test "$1 $2 $3 $4 $5" = "-layout -enc UTF-8 -eol unix" || exit 3
echo text >> "$FIXTURE/calls"
cp "$FIXTURE/layer" "$7"
"#,
        ),
        (
            "bin/pdftoppm",
            r#"
test -z "${MISTRAL_API_KEY+x}" && test -s "$8" && test "$1 $3 $5 $6 $7" = "-f -l -scale-to 1800 -png" || exit 4
echo "$2-$4" >> "$FIXTURE/calls"
for ((i=$2; i<=$4; i++)); do
    printf -v path '%s-%04d.png' "$9" "$i"
    cp "$FIXTURE/render.png" "$path"
done
"#,
        ),
        (
            "fake-ocr",
            r#"
echo "ocr $5" >> "$FIXTURE/calls"
mkdir -p "$(dirname "$7")"
for page in ${5//,/ }; do
    printf '# Page %s\n\nRecognized scan %s\n\n' "$page" "$page" >> "$7"
done
"#,
        ),
    ] {
        let path = base.join(binary);
        fs::write(&path, format!("#!/usr/bin/env bash\nset -eu\n{body}")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn local_text_skips_existing_and_empty_pages_and_does_not_fall_back_to_ocr() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let root = base.join("first");
    pdf(&root, "vendor", 6);
    // Treat any Markdown in the PDF as text, even a fake header or image.
    fake_extractors(
        base,
        "Text A\n# Page 200\n![literal](../logo.png)\x0c \n\x0cOld C\x0cText D\x0cText E\x0cText F\x0c",
    );
    fs::create_dir_all(root.join("docs/ocr")).unwrap();
    let saved = root.join("docs/ocr/vendor.md");
    fs::write(&saved, "# Page 3\n\nVerified C\n").unwrap();
    let args = json!({"directory":root, "documents":[{"id":"vendor","pdf":"datasheets/vendor.pdf","parts":["ABC-1"]}],"extract_missing":true,"max_extract_pages":3});
    let a = call(base, "docs_sync", args.clone(), 99);
    assert_eq!(a["outcome"], "partial", "{a}");
    assert_eq!(a["result"]["stats"]["extracted_pages"], 3, "{a}");
    assert_eq!(a["result"]["details"][0]["missing_pages"], json!([2, 6]));
    let b = call(base, "docs_sync", args.clone(), 99);
    assert_eq!(b["result"]["details"][0]["status"], "needs_ocr", "{b}");
    assert_eq!(b["result"]["details"][0]["missing_page_count"], 1);
    assert_eq!(b["result"]["details"][0]["missing_pages"], json!([2]));
    assert_eq!(b["result"]["stats"]["images"], 4);
    let unchanged = fs::read(root.join("docs/index.json")).unwrap();
    for input in [args, json!({"directory":root})] {
        let idle = call(base, "docs_sync", input, 99);
        assert_eq!(idle["result"]["stats"]["extract_calls"], 0, "{idle}");
        assert_eq!(idle["result"]["stats"]["ocr_calls"], 0);
        assert_eq!(idle["result"]["details"][0]["status"], "needs_ocr");
        assert_eq!(unchanged, fs::read(root.join("docs/index.json")).unwrap());
    }
    assert_eq!(
        fs::read_to_string(&saved).unwrap(),
        "# Page 3\n\nVerified C\n"
    );
    let found = call(
        base,
        "docs_query",
        json!({"directory":root,"part":"abc-1","query":"text a","include_images":true}),
        0,
    );
    let hit = &found["result"]["hits"][0];
    assert_eq!(hit["page"], 1, "{found}");
    assert!(hit["text"].as_str().unwrap().contains("# Page 200"));
    assert_eq!(hit["images"], json!(["ocr/vendor_images/page-001.png"]));
    assert_eq!(hit["previews"][0]["index"], 0);
    assert_eq!(
        fs::read_to_string(base.join("calls")).unwrap(),
        "text\n1-1\n4-5\ntext\n6-6\n"
    );

    // An independent opt-in sends just the outstanding page to the fixture.
    let paid = call(
        base,
        "docs_sync",
        json!({"directory":root,"ocr_missing":true}),
        1,
    );
    // The page without text comes before better text for the others.
    assert_eq!(paid["result"]["stats"]["ocr_pages"], 1, "{paid}");
    assert_eq!(paid["result"]["stats"]["ready"], 1, "{paid}");
    assert_eq!(paid["result"]["stats"]["ocr_deferred"], 1, "{paid}");
    let other = base.join("second");
    fs::create_dir(&other).unwrap();
    let reused = call(
        base,
        "parts_acquire",
        json!({
            "docs":"extract","cache":"offline","docs_directory":other,
            "parts":[{"native":"ABC-1"}]
        }),
        99,
    );
    let stats = &reused["result"]["docs"]["stats"];
    assert_eq!(stats["restored"], 1, "{reused}");
    assert_eq!(stats["ready"], 1);
    assert_eq!(stats["extract_calls"], 0);
    assert_eq!(stats["ocr_calls"], 0);
    assert_eq!(
        fs::read_to_string(base.join("calls")).unwrap(),
        "text\n1-1\n4-5\ntext\n6-6\nocr 2\n"
    );
}

#[cfg(unix)]
#[test]
fn part_batch_can_extract_without_network_or_ocr_and_restore_from_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let root = base.join("local");
    pdf(&root, "device", 2);
    fake_extractors(base, "Pad map\n1 A   2 B\x0cPackage drawing\x0c");
    let spec = json!({"id":"device","pdf":"datasheets/device.pdf","ocr":"ocr/manual dir/Sheet 1.md","parts":["Part-A"]});
    let scan = call(
        base,
        "docs_sync",
        json!({"directory":root,"documents":[spec]}),
        99,
    );
    assert_eq!(scan["result"]["details"][0]["status"], "missing_pages");
    assert!(!base.join("calls").exists());
    let batch = call(
        base,
        "parts_acquire",
        json!({"parts":[{"native":"Part-A"}],
        "cache":"offline","docs":"extract","docs_directory":root}),
        99,
    );
    let doc = &batch["result"]["docs"];
    assert_eq!(doc["stats"]["extracted_pages"], 2, "{batch}");
    assert_eq!(doc["stats"]["ready"], 1);
    assert_eq!(doc["stats"]["ocr_calls"], 0);
    assert_eq!(
        doc["details"][0]["ocr"],
        json!(["ocr/manual dir/Sheet 1.md"])
    );
    let image = root.join("docs/ocr/manual dir/device_images/page-002.png");
    assert!(image.is_file());
    fs::remove_file(&image).unwrap();
    let restored = call(
        base,
        "docs_sync",
        json!({"directory":root,"extract_missing":true}),
        99,
    );
    assert_eq!(restored["outcome"], "complete", "{restored}");
    assert!(image.is_file());
    assert_eq!(
        fs::read_to_string(base.join("calls")).unwrap(),
        "text\n1-2\n"
    );
}

#[test]
fn local_extraction_is_explicit_and_separate_from_paid_ocr() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let root = base.join("bad");
    fs::create_dir(&root).unwrap();
    for mut args in [
        json!({"extract_missing":true,"ocr_missing":true}),
        json!({"max_extract_pages":20}),
        json!({"extract_missing":true,"max_extract_pages":0}),
        json!({"extract_missing":true,"max_extract_pages":501}),
    ] {
        args["directory"] = json!(root);
        let invalid = call(base, "docs_sync", args, 99);
        assert_eq!(invalid["outcome"], "failed", "{invalid}");
        assert!(!root.join("docs").exists());
    }
}

#[cfg(unix)]
#[test]
fn local_failures_keep_pdf_retryable_and_preserve_local_content() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let root = base.join("project");
    pdf(&root, "test", 2);
    let args = json!({"directory":root,"extract_missing":true});
    for text in ["one page\x0c", "one\x0ctwo\x0c"] {
        fake_extractors(base, text);
        fs::write(base.join("render.png"), "invalid image").unwrap();
        let bad = call(base, "docs_sync", args.clone(), 99);
        assert_eq!(bad["outcome"], "partial", "{bad}");
        assert_eq!(bad["result"]["details"][0]["status"], "missing_pages");
        assert_eq!(bad["result"]["stats"]["extracted_pages"], 0);
        assert_eq!(bad["result"]["stats"]["ocr_calls"], 0);
        assert!(!root.join("docs/ocr/test.md").exists());
        assert!(!root.join("docs/ocr/test_images").exists());
    }
    fake_extractors(base, "one\x0ctwo\x0c");
    let ready = call(base, "docs_sync", args.clone(), 99);
    assert_eq!(ready["outcome"], "complete", "{ready}");
    let manual = root.join("docs/ocr/test.md");
    fs::write(&manual, "# Page 1\n\nHand checked\n").unwrap();
    let modified = call(base, "docs_sync", args, 99);
    assert_eq!(modified["result"]["details"][0]["status"], "modified");
    assert_eq!(modified["result"]["stats"]["extract_calls"], 0);
    assert_eq!(
        fs::read_to_string(&manual).unwrap(),
        "# Page 1\n\nHand checked\n"
    );
}

#[cfg(unix)]
#[test]
fn empty_layer_does_not_consume_render_budget_or_spin_on_resync() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let project = base.join("project");
    pdf(&project, "photo", 24);
    fake_extractors(base, &" \n\x0c".repeat(24));
    let args = json!({"directory":project,"extract_missing":true,"max_extract_pages":1});
    let report = call(base, "docs_sync", args.clone(), 99);
    let doc = &report["result"]["details"][0];
    assert_eq!(doc["status"], "needs_ocr", "{report}");
    assert_eq!(doc["missing_page_count"], 24);
    assert_eq!(report["result"]["stats"]["needs_ocr"], 1);
    assert_eq!(report["result"]["stats"]["extract_deferred"], 0);
    assert_eq!(doc["missing_pages"].as_array().unwrap().len(), 20);
    assert_eq!(doc["ocr"], json!([]));
    let repeated = call(base, "docs_sync", args, 99);
    assert_eq!(repeated["result"]["stats"]["extract_calls"], 0);
    assert_eq!(fs::read_to_string(base.join("calls")).unwrap(), "text\n");
    assert!(!project.join("docs/ocr/photo.md").exists());
    // Manual additions can complete an earlier textless document.
    fs::write(
        project.join("docs/ocr/photo.md"),
        (1..=24)
            .map(|p| format!("# Page {p}\n\nReviewed drawing\n"))
            .collect::<String>(),
    )
    .unwrap();
    let complete = call(base, "docs_sync", json!({"directory":project}), 0);
    assert_eq!(complete["outcome"], "complete", "{complete}");
}

#[cfg(unix)]
#[test]
fn extraction_does_not_publish_siblings_on_figure_conflict() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let project = base.join("project");
    pdf(&project, "sheet", 2);
    fake_extractors(base, "A\x0cB\x0c");
    let dir = project.join("docs/ocr/sheet_images");
    fs::create_dir_all(&dir).unwrap();
    let existing = dir.join("page-002.png");
    fs::write(&existing, "Existing annotation").unwrap();
    let report = call(
        base,
        "docs_sync",
        json!({"directory":project,"extract_missing":true}),
        0,
    );
    assert_eq!(report["outcome"], "partial", "{report}");
    assert!(
        report["warnings"]
            .to_string()
            .contains("Preserved different local file")
    );
    assert_eq!(fs::read_to_string(existing).unwrap(), "Existing annotation");
    assert!(!dir.join("page-001.png").exists());
    assert!(!project.join("docs/ocr/sheet.md").exists());
}

#[cfg(unix)]
#[test]
fn one_budget_warning_counts_partial_and_unstarted_documents() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let project = base.join("project");
    for id in ["part1", "part2", "part3"] {
        pdf(&project, id, 2);
    }
    fake_extractors(base, "Text A\x0cText B\x0c");
    let first = call(
        base,
        "docs_sync",
        json!({"directory":project,"extract_missing":true,"max_extract_pages":1}),
        10,
    );
    assert_eq!(first["outcome"], "partial", "{first}");
    assert_eq!(first["warnings"].as_array().unwrap().len(), 1, "{first}");
    let stats = &first["result"]["stats"];
    assert_eq!(stats["extract_deferred"], 3);
    assert_eq!(stats["extract_calls"], 1);
    assert_eq!(stats["needs_ocr"], 0);
    assert_eq!(stats["ocr_deferred"], 0);
    let details = first["result"]["details"].as_array().unwrap();
    assert_eq!(details.len(), 3);
    assert_eq!(details[0]["missing_pages"], json!([2]));
    assert_eq!(details[1]["missing_pages"], json!([1, 2]));
    let disabled = call(
        base,
        "docs_sync",
        json!({"directory":project,"ocr_missing":true}),
        0,
    );
    assert_eq!(
        disabled["warnings"].as_array().unwrap().len(),
        1,
        "{disabled}"
    );
    assert_eq!(disabled["result"]["stats"]["ocr_deferred"], 3);
    assert_eq!(disabled["result"]["stats"]["ocr_calls"], 0);
    let complete = call(
        base,
        "docs_sync",
        json!({"directory":project,"extract_missing":true}),
        10,
    );
    assert_eq!(complete["outcome"], "complete", "{complete}");
    assert_eq!(complete["result"]["stats"]["extract_deferred"], 0);
    assert_eq!(complete["result"]["stats"]["ready"], 3);
}

#[cfg(unix)]
#[test]
fn original_pages_work_without_text_and_preserve_order_and_index() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let project = base.join("project");
    pdf(&project, "photo", 6);
    fake_extractors(base, &"\x0c".repeat(6));
    let sync = call(
        base,
        "docs_sync",
        json!({"directory":project,"extract_missing":true}),
        10,
    );
    assert_eq!(sync["result"]["stats"]["needs_ocr"], 1);
    let index = project.join("docs/index.json");
    let snapshot = fs::read(&index).unwrap();
    let args = json!({"directory":project,"document":"photo","render_pages":true,"pages":[6,2,1]});
    let direct = call(base, "docs_query", args.clone(), 10);
    assert_eq!(direct["outcome"], "complete", "{direct}");
    assert_eq!(direct["result"]["document_status"], "needs_ocr");
    let hits = direct["result"]["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 3);
    for (i, page) in [6, 2, 1].into_iter().enumerate() {
        let hit = &hits[i];
        assert_eq!(hit["id"], "photo");
        assert_eq!(hit["page"], page);
        assert!(hit.get("text").is_none());
        assert_eq!(hit["previews"], json!([{"index":i,"source":"pdf"}]));
    }
    assert_eq!(fs::read(index).unwrap(), snapshot);
    assert!(
        fs::read_dir(project.join("docs/ocr"))
            .unwrap()
            .next()
            .is_none()
    );
    // Neither a forged/stale index revision nor a replacement PDF can be used.
    pdf(&project, "photo", 7);
    let changed = call(base, "docs_query", args, 10);
    assert_eq!(changed["outcome"], "failed", "{changed}");
    assert!(changed.to_string().contains("PDF changed"));
    assert_eq!(
        fs::read_to_string(base.join("calls")).unwrap(),
        "text\n1-2\n6-6\n"
    );
}

#[cfg(unix)]
#[test]
fn original_page_request_is_bounded_and_unambiguous() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let project = base.join("project");
    pdf(&project, "photo", 6);
    fake_extractors(base, "");
    call(base, "docs_sync", json!({"directory":project}), 0);
    for fields in [
        json!({"document":null}),
        json!({"document":"unknown"}),
        json!({"pages":[]}),
        json!({"pages":[0]}),
        json!({"pages":[7]}),
        json!({"pages":[2,2]}),
        json!({"pages":[1,2,3,4,5]}),
        json!({"part":"test"}),
        json!({"query":"text"}),
        json!({"include_images":true}),
        json!({"limit":5}),
    ] {
        let mut args =
            json!({"directory":project,"render_pages":true,"document":"photo","pages":[1]});
        args.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let reply = call(base, "docs_query", args, 10);
        assert_eq!(reply["outcome"], "failed", "{fields} {reply}");
    }
    assert!(!base.join("calls").exists());
    fs::write(base.join("render.png"), b"broken").unwrap();
    let failed = call(
        base,
        "docs_query",
        json!({"directory":project,"document":"photo","render_pages":true,"pages":[1]}),
        10,
    );
    assert_eq!(failed["outcome"], "failed", "{failed}");
    assert!(failed.to_string().contains("Unreadable page image"));
}

#[cfg(unix)]
#[test]
fn changed_figure_is_not_sent_as_evidence_and_pdf_is_still_available() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let project = base.join("project");
    pdf(&project, "data", 1);
    fake_extractors(base, "Table\x0c");
    let sync = call(
        base,
        "docs_sync",
        json!({"directory":project,"extract_missing":true}),
        0,
    );
    assert_eq!(sync["outcome"], "complete", "{sync}");
    image::RgbImage::new(7, 8)
        .save(project.join("docs/ocr/data_images/page-001.png"))
        .unwrap();
    let stale = call(
        base,
        "docs_query",
        json!({"directory":project,"document":"data","pages":[1],"include_images":true}),
        0,
    );
    assert_eq!(stale["outcome"], "partial", "{stale}");
    assert!(stale["warnings"].to_string().contains("Figure changed"));
    assert_eq!(stale["result"]["hits"][0]["previews"], json!([]));
    fs::write(project.join("docs/ocr/data.md"), "unindexed edit").unwrap();
    let page = call(
        base,
        "docs_query",
        json!({"directory":project,"document":"data","pages":[1],"render_pages":true}),
        0,
    );
    assert_eq!(page["outcome"], "complete", "{page}");
    assert_eq!(page["result"]["hits"][0]["previews"][0]["source"], "pdf");
    assert_eq!(
        fs::read_to_string(base.join("calls")).unwrap(),
        "text\n1-1\n1-1\n"
    );
}

#[cfg(unix)]
#[test]
fn missing_poppler_is_reported_once_with_a_reason_per_document() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let root = base.join("docs-root");
    pdf(&root, "first", 2);
    pdf(&root, "second", 2);
    let empty = base.join("empty-path");
    fs::create_dir_all(&empty).unwrap();
    let args = json!({"directory":root,"documents":[
        {"id":"first","pdf":"datasheets/first.pdf","parts":["A-1"]},
        {"id":"second","pdf":"datasheets/second.pdf","parts":["B-1"]}],
        "extract_missing":true});
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"))
        .env("PATH", &empty)
        .env("FOILFERN_DOCS_CACHE", base.join("user-cache"))
        .arg("--workspace")
        .arg(base.join("ws"))
        .args(["call", "docs_sync", &args.to_string()])
        .output()
        .unwrap();
    let record: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&output.stderr)));
    let result = &record["response"]["structuredContent"];
    let warnings: Vec<_> = result["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|w| w.as_str())
        .filter(|w| w.contains("Poppler"))
        .collect();
    assert_eq!(warnings.len(), 1, "{result}");
    assert!(warnings[0].contains("pdftotext"), "{warnings:?}");
    let details = result["result"]["details"].as_array().unwrap();
    assert_eq!(details.len(), 2, "{result}");
    for detail in details {
        assert!(
            detail["reason"].as_str().unwrap().contains("Poppler"),
            "{detail}"
        );
    }
    assert_eq!(result["result"]["stats"]["extract_calls"], 1, "{result}");
}

#[cfg(unix)]
#[test]
fn recognized_pages_replace_the_text_layer_and_serve_other_workspaces() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let first = base.join("first");
    pdf(&first, "vendor", 3);
    fake_extractors(base, "Raw A\x0cRaw B\x0cRaw C\x0c");
    let document = json!([{"id":"vendor","pdf":"datasheets/vendor.pdf","parts":["ABC-1"]}]);
    let text = call(
        base,
        "docs_sync",
        json!({"directory":first,"documents":document,"extract_missing":true}),
        99,
    );
    assert_eq!(text["result"]["stats"]["ready"], 1, "{text}");
    let source = |directory: &Path, workspace: &str| {
        let found = call_in(
            base,
            workspace,
            "docs_query",
            json!({"directory":directory,"document":"vendor","pages":[2]}),
            0,
        );
        assert_eq!(found["result"]["total"], 1, "{found}");
        found["result"]["hits"][0]["source"].clone()
    };
    assert_eq!(source(&first, "ws"), "text_layer");

    // The text layer does not keep a page from being recognized.
    let paid = call(
        base,
        "docs_sync",
        json!({"directory":first,"ocr_missing":true}),
        99,
    );
    assert_eq!(paid["result"]["stats"]["ocr_pages"], 3, "{paid}");
    assert_eq!(paid["outcome"], "complete", "{paid}");
    assert_eq!(source(&first, "ws"), "ocr");

    // Another project in another workspace has the same PDF.
    let second = base.join("second");
    pdf(&second, "vendor", 3);
    let reused = call_in(
        base,
        "other-ws",
        "docs_sync",
        json!({"directory":second,"documents":document}),
        0,
    );
    assert_eq!(reused["result"]["stats"]["restored_pages"], 3, "{reused}");
    assert_eq!(reused["result"]["stats"]["ready"], 1);
    assert_eq!(source(&second, "other-ws"), "ocr");
    let calls = fs::read_to_string(base.join("calls")).unwrap();
    assert_eq!(calls.matches("ocr ").count(), 1, "{calls}");
}

#[cfg(unix)]
#[test]
fn large_documents_are_searched_first_and_recognized_by_page() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let first = base.join("first");
    pdf(&first, "manual", 151);
    let layer: String = (1..=151).map(|n| format!("Section {n}\x0c")).collect();
    fake_extractors(base, &layer);
    let document = json!([{"id":"manual","pdf":"datasheets/manual.pdf","parts":["ABC-1"]}]);
    let indexed = call(
        base,
        "docs_sync",
        json!({"directory":first,"documents":document,"ocr_missing":true}),
        999,
    );
    assert_eq!(indexed["result"]["stats"]["ocr_pages"], 0, "{indexed}");
    assert_eq!(indexed["result"]["stats"]["text_layer_only"], 1);
    let found = call(
        base,
        "docs_query",
        json!({"directory":first,"query":"section 77"}),
        0,
    );
    assert_eq!(found["result"]["hits"][0]["page"], 77, "{found}");
    let pages = |directory: &Path, workspace: &str, selection: &str| {
        call_in(
            base,
            workspace,
            "docs_sync",
            json!({"directory":directory,"ocr_pages":{"manual":selection}}),
            999,
        )
    };
    let picked = pages(&first, "ws", "77-78,90");
    assert_eq!(picked["result"]["stats"]["ocr_pages"], 3, "{picked}");
    let again = pages(&first, "ws", "77-79");
    assert_eq!(again["result"]["stats"]["ocr_pages"], 1, "{again}");

    // Single pages are shared as well.
    let second = base.join("second");
    pdf(&second, "manual", 151);
    call_in(
        base,
        "other-ws",
        "docs_sync",
        json!({"directory":second,"documents":document}),
        0,
    );
    let shared = pages(&second, "other-ws", "77,90");
    assert_eq!(shared["result"]["stats"]["ocr_calls"], 0, "{shared}");
    let calls = fs::read_to_string(base.join("calls")).unwrap();
    assert!(calls.ends_with("ocr 77,78,90\nocr 79\n"), "{calls}");

    for (id, selection) in [("manual", "150-152"), ("unknown", "1")] {
        let bad = call(
            base,
            "docs_sync",
            json!({"directory":first,"ocr_pages":{id:selection}}),
            999,
        );
        let text = bad.to_string();
        assert!(
            text.contains("Invalid page selection") || text.contains("Unknown document"),
            "{bad}"
        );
    }
}
