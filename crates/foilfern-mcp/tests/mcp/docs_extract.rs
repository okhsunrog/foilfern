//! Public CLI controls for local document extraction. Poppler stubs test
//! command selection and page ownership without external tools or a network.
use super::docs::call;
use serde_json::json;
use std::fs;
#[cfg(unix)]
use {super::docs::pdf, std::path::Path};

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
    assert_eq!(paid["result"]["stats"]["ocr_pages"], 1, "{paid}");
    assert_eq!(paid["outcome"], "complete");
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
