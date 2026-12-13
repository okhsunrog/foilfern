//! File-level interoperability with upstream: round-trips of all files in
//! the upstream test data, and comparisons with the upstream `librepcb-cli`
//! (file format migrations, rule checks, exports).

mod board_export;
mod drc_cli;
mod file_format_migration;
mod geometry_roundtrip;
mod interactive_html_bom;
mod library_roundtrip;
mod package_roundtrip;
mod project_exports;
mod project_roundtrip;
mod sexpression_roundtrip;

/// Give each CLI a writable tree even if the reference checkout lives in
/// a read-only store. Copy file contents, never the source permissions.
fn copy_dir(src: &std::path::Path, dst: &std::path::Path) {
    for entry in walkdir::WalkDir::new(src) {
        let entry = entry.unwrap();
        let target = dst.join(entry.path().strip_prefix(src).unwrap());
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
        } else {
            let mut input = std::fs::File::open(entry.path()).unwrap();
            let mut output = std::fs::File::create_new(target).unwrap();
            std::io::copy(&mut input, &mut output).unwrap();
        }
    }
}

#[cfg(unix)]
#[test]
fn scratch_copy_can_edit_read_only_fixture() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("reference");
    let dst = tmp.path().join("scratch");
    fs::create_dir_all(src.join("boards")).unwrap();
    for file in [".librepcb-project", "boards/example.lp"] {
        fs::write(src.join(file), b"original").unwrap();
        fs::set_permissions(src.join(file), fs::Permissions::from_mode(0o444)).unwrap();
    }
    copy_dir(&src, &dst);
    for file in [".librepcb-project", "boards/example.lp"] {
        assert_eq!(fs::read(dst.join(file)).unwrap(), b"original");
        fs::write(dst.join(file), b"changed").unwrap();
        assert_eq!(fs::read(src.join(file)).unwrap(), b"original");
        assert!(
            fs::metadata(src.join(file))
                .unwrap()
                .permissions()
                .readonly()
        );
    }
}
