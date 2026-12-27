//! Run the copy-only picker fixtures without a display or the VTE oracle.
#[allow(dead_code)]
#[path = "../src/artifact_uri.rs"]
mod artifact_uri;
#[allow(dead_code)]
#[path = "../src/quick_select.rs"]
mod quick_select;

#[path = "../src/local_reference.rs"]
mod local_reference;

#[test]
fn terminal_hit_testing_and_quick_select_agree_on_local_ranges() {
    use local_reference::{parse_candidate, SourcePosition};

    for (text, path) in [
        ("src/lib.rs:12-16", "src/lib.rs"),
        ("./lib.rs:12-16", "./lib.rs"),
        ("\"/work/项目 甲/lib.rs:12-16\"", "/work/项目 甲/lib.rs"),
    ] {
        let mut picker = quick_select::QuickSelect::new();
        picker.scan(text);
        picker.filter("ext:rs 行号：14");
        let copied = picker.copy_at(0).expect("line 14 overlaps the range");
        assert_eq!(copied, format!("{path}:12-16"));
        assert_eq!(picker.copy_paths().as_deref(), Some(path));
        // The filename and the trailing line number must hit the same target.
        for part in ["lib.rs", "16"] {
            let hit =
                jterm_core::link::document_local_source_at(text, text.find(part).unwrap()).unwrap();
            assert!(hit.location.is_none());
            let candidate = parse_candidate(&hit.target).unwrap();
            assert_eq!(candidate.exact_path, copied);
            let fallback = candidate.source_location.unwrap();
            assert_eq!(fallback.path, path);
            assert_eq!(
                fallback.position,
                SourcePosition::Lines {
                    first: 12,
                    last: 16
                }
            );
        }
    }
}

#[test]
fn copied_diagnostics_resolve_to_the_original_files_and_source_positions() {
    use jterm_core::link::{document_local_source_at, SourceLocation};
    use local_reference::{parse_candidate, SourcePosition};

    let mut picker = quick_select::QuickSelect::new();
    picker.scan(
        "src/App.cs(008,3): error\nsrc/App.cs:8:3: same error\n\
         README.md#L7-L10\n\"/work/项目 甲/lib.rs#L12-L16\"\n\
         https://example.org/lib.rs#L12-L16\nsrc/no-position.rs",
    );
    let locations = picker.copy_locations().unwrap();
    assert_eq!(
        locations,
        "\"/work/项目 甲/lib.rs:12-16\"\n./README.md:7-10\nsrc/App.cs:8:3"
    );
    // Follow each copied position as it would appear in a new terminal.
    for (path, position) in [
        (
            "src/App.cs",
            SourcePosition::Point(SourceLocation {
                line: 8,
                column: Some(3),
            }),
        ),
        ("./README.md", SourcePosition::Lines { first: 7, last: 10 }),
        (
            "/work/项目 甲/lib.rs",
            SourcePosition::Lines {
                first: 12,
                last: 16,
            },
        ),
    ] {
        let hit = document_local_source_at(&locations, locations.find(path).unwrap()).unwrap();
        let target = parse_candidate(&hit.target)
            .unwrap()
            .source_location
            .unwrap();
        assert_eq!(target.path, path);
        assert_eq!(target.position, position);
    }
    // Supply one row at a time in picker order. A new multi-line screen
    // would be scanned from the bottom up.
    let mut again = quick_select::QuickSelect::new();
    for line in locations.lines() {
        again.scan(line);
    }
    assert_eq!(again.copy_locations(), Some(locations));
}
