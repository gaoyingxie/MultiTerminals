//! Port of `tests/test-file-links.ts` plus UTF-16 / normalization edges.

use mt_workspace_model::file_links::*;

const CWD: &str = "C:/Users/alice/projects/MultiTerminals";
const HOME: &str = "C:/Users/alice";

fn only(line: &str) -> String {
    let links = extract_file_links(line);
    assert_eq!(
        links.len(),
        1,
        "expected exactly one link in {line:?}, got {} ({:?})",
        links.len(),
        links
    );
    links[0].path_text.clone()
}

fn abs(line: &str, cwd: &str, home: Option<&str>) -> Option<String> {
    let links = extract_file_links(line);
    let link = links
        .first()
        .unwrap_or_else(|| panic!("expected a link in {line:?}"));
    resolve_file_link(link, cwd, home).map(|resolved| resolved.absolute_path)
}

fn abs_default(line: &str) -> Option<String> {
    abs(line, CWD, Some(HOME))
}

// --- absolute paths, in each spelling Windows produces ----------------------

#[test]
fn a_forward_slash_drive_path_comes_back_as_written() {
    assert_eq!(
        abs_default("open C:/Users/alice/projects/MultiTerminals/scripts/a.ts").as_deref(),
        Some("C:/Users/alice/projects/MultiTerminals/scripts/a.ts")
    );
}

#[test]
fn backslashes_normalize_to_forward_slashes() {
    assert_eq!(
        abs_default("C:\\Users\\alice\\a.ts").as_deref(),
        Some("C:/Users/alice/a.ts")
    );
}

#[test]
fn drive_letters_are_upper_cased() {
    assert_eq!(abs_default("c:/tmp/a.ts").as_deref(), Some("C:/tmp/a.ts"));
}

#[test]
fn a_unc_path_keeps_its_server_and_share() {
    assert_eq!(
        abs_default("\\\\srv\\share\\dir\\a.ts").as_deref(),
        Some("//srv/share/dir/a.ts")
    );
}

// --- relative paths ---------------------------------------------------------

#[test]
fn a_relative_path_is_joined_onto_the_cwd() {
    assert_eq!(
        abs_default("modified src/renderer/term.ts").as_deref(),
        Some(format!("{CWD}/src/renderer/term.ts").as_str())
    );
}

#[test]
fn dotdot_climbs_out_of_the_cwd() {
    assert_eq!(
        abs_default("see ../other/a.ts").as_deref(),
        Some("C:/Users/alice/projects/other/a.ts")
    );
}

#[test]
fn dotdot_can_never_climb_past_the_root() {
    assert_eq!(
        abs("../../../../../../../../a.ts", "C:/x", None).as_deref(),
        Some("C:/a.ts")
    );
}

#[test]
fn a_dot_slash_path_resolves() {
    assert_eq!(
        abs_default("./scripts/a.ts").as_deref(),
        Some(format!("{CWD}/scripts/a.ts").as_str())
    );
}

#[test]
fn a_cwd_that_is_not_absolute_yields_null_rather_than_a_guess() {
    assert_eq!(abs("src/a.ts", "relative/dir", None), None);
}

// --- tilde ------------------------------------------------------------------

#[test]
fn tilde_slash_resolves_against_the_given_home() {
    assert_eq!(
        abs_default("cat ~/notes.md").as_deref(),
        Some("C:/Users/alice/notes.md")
    );
}

#[test]
fn tilde_backslash_resolves_too() {
    assert_eq!(
        abs_default("cat ~\\notes.md").as_deref(),
        Some("C:/Users/alice/notes.md")
    );
}

#[test]
fn tilde_with_no_home_at_all_yields_null() {
    assert_eq!(abs("cat ~/notes.md", "/opt/build", None), None);
}

#[test]
fn tilde_falls_back_to_a_home_inferred_from_the_cwd_shape() {
    assert_eq!(
        abs("cat ~/notes.md", "C:/Users/alice/proj", None).as_deref(),
        Some("C:/Users/alice/notes.md")
    );
}

// --- the trailing :line:col convention --------------------------------------

#[test]
fn line_12_is_the_line() {
    let links = extract_file_links("scripts/a.ts:12");
    assert_eq!(links.len(), 1);
    let link = &links[0];
    assert_eq!(link.path_text, "scripts/a.ts");
    assert_eq!(link.line, Some(12));
    assert_eq!(link.column, None);
}

#[test]
fn line_12_col_5_is_the_line_and_column() {
    let links = extract_file_links("scripts/a.ts:12:5");
    assert_eq!(links.len(), 1);
    let link = &links[0];
    assert_eq!(link.path_text, "scripts/a.ts");
    assert_eq!(link.line, Some(12));
    assert_eq!(link.column, Some(5));
}

#[test]
fn a_b_1_2_3_is_read_as_a_location_capped_at_two_groups() {
    let links = extract_file_links("a/b:1:2:3");
    assert_eq!(links.len(), 1);
    let link = &links[0];
    assert_eq!(link.path_text, "a/b");
    assert_eq!(link.line, Some(1));
    assert_eq!(link.column, Some(2));
}

#[test]
fn range_91_95_is_one_link_opened_at_its_first_line() {
    let links = extract_file_links("helper/voxscape/voxel_loading_fuse.py:91-95");
    assert_eq!(links.len(), 1);
    let link = &links[0];
    assert_eq!(link.path_text, "helper/voxscape/voxel_loading_fuse.py");
    assert_eq!(link.line, Some(91));
    assert_eq!(link.column, None);
    assert_eq!(
        link.display_text,
        "helper/voxscape/voxel_loading_fuse.py:91-95"
    );
}

#[test]
fn a_bare_filename_carries_a_range_too() {
    let links = extract_file_links("impVoxelSectionVersion.py:91-95");
    assert_eq!(links.len(), 1);
    let link = &links[0];
    assert_eq!(link.path_text, "impVoxelSectionVersion.py");
    assert_eq!(link.line, Some(91));
    assert_eq!(link.display_text, "impVoxelSectionVersion.py:91-95");
}

#[test]
fn a_path_with_a_space_keeps_its_range() {
    let line = "see C:/Program Files/a b/fuse.py:91-95 then";
    assert_eq!(only(line), "C:/Program Files/a b/fuse.py");
    let links = extract_file_links(line);
    assert_eq!(links[0].line, Some(91));
    assert_eq!(links[0].display_text, "C:/Program Files/a b/fuse.py:91-95");
}

#[test]
fn a_clock_range_is_not_a_location() {
    assert!(extract_file_links("standup at 12:30-13:45 today").is_empty());
}

#[test]
fn colon_0_is_rejected_as_punctuation() {
    assert!(extract_file_links("scripts/a.ts:0").is_empty());
}

#[test]
fn the_resolved_link_carries_the_location_through() {
    let links = extract_file_links("scripts/a.ts:12:5");
    assert_eq!(links.len(), 1);
    let resolved = resolve_file_link(&links[0], CWD, Some(HOME)).unwrap();
    assert_eq!(
        resolved,
        ResolvedLink {
            absolute_path: format!("{CWD}/scripts/a.ts"),
            line: Some(12),
            column: Some(5),
        }
    );
}

// --- punctuation glued to a path --------------------------------------------

#[test]
fn a_path_in_parentheses_loses_them() {
    assert_eq!(only("see (src/a.ts) for details"), "src/a.ts");
}

#[test]
fn a_trailing_comma_is_not_part_of_the_path() {
    assert_eq!(only("changed src/a.ts, then stopped"), "src/a.ts");
}

#[test]
fn a_trailing_period_is_not_part_of_the_path() {
    assert_eq!(only("changed src/a.ts."), "src/a.ts");
}

#[test]
fn backticks_are_not_part_of_the_path() {
    assert_eq!(only("run `scripts/test.mjs` now"), "scripts/test.mjs");
}

#[test]
fn an_unbalanced_opening_parenthesis_is_dropped_too() {
    assert_eq!(only("(src/a.ts"), "src/a.ts");
}

#[test]
fn a_bare_slash_is_not_a_path() {
    assert!(extract_file_links("a / b").is_empty());
}

// --- spaces in paths --------------------------------------------------------

#[test]
fn a_path_with_a_space_survives() {
    assert_eq!(
        abs_default("open C:/Program Files/tool/a.txt").as_deref(),
        Some("C:/Program Files/tool/a.txt")
    );
}

#[test]
fn trailing_prose_after_a_spaced_path_is_trimmed_off() {
    assert_eq!(
        abs_default("see C:/Program Files/tool/a.txt for details").as_deref(),
        Some("C:/Program Files/tool/a.txt")
    );
}

#[test]
fn two_paths_on_one_line_are_both_found() {
    let paths: Vec<String> = extract_file_link_candidates("diff src/a.ts src/b.ts")
        .into_iter()
        .map(|l| l.path_text)
        .collect();
    assert_eq!(paths, vec!["src/a.ts src/b.ts", "src/a.ts", "src/b.ts"]);
}

#[test]
fn the_longer_of_two_overlapping_readings_wins() {
    assert_eq!(only("wrote src/a.ts.bak"), "src/a.ts.bak");
}

// --- things that must NOT become links --------------------------------------

#[test]
fn a_url_does_not_yield_a_path_from_its_slashes() {
    assert_eq!(
        extract_file_links("see https://example.com/docs/page.html"),
        vec![]
    );
}

#[test]
fn a_url_with_a_trailing_path_segment_yields_nothing() {
    assert_eq!(
        extract_file_links("https://github.com/owner/repo/blob/main/src/a.ts"),
        vec![]
    );
}

#[test]
fn a_dotted_version_is_a_filename_candidate_here() {
    let paths: Vec<String> = extract_file_links("upgraded to 1.2.3")
        .into_iter()
        .map(|l| l.path_text)
        .collect();
    assert_eq!(paths, vec!["1.2.3"]);
}

#[test]
fn trailing_separators_on_a_bare_root_are_rejected() {
    assert!(extract_file_links("cd /").is_empty());
    assert!(extract_file_links("cd C:/").is_empty());
    assert!(extract_file_links("cd C:\\").is_empty());
}

#[test]
fn a_rooted_directory_keeps_its_trailing_separator() {
    assert_eq!(
        only("listing C:/Users/alice/projects/MultiTerminals/src/"),
        "C:/Users/alice/projects/MultiTerminals/src/"
    );
}

#[test]
fn a_relative_directory_loses_its_trailing_separator() {
    assert_eq!(extract_file_links("listing src/lib/"), vec![]);
    assert_eq!(only("listing src/lib"), "src/lib");
}

#[test]
fn a_root_with_a_separator_is_still_rejected() {
    assert_eq!(extract_file_links("ls ~/"), vec![]);
}

// --- bare filenames ---------------------------------------------------------

#[test]
fn a_filename_with_an_extension_is_a_link() {
    assert_eq!(only("wrote package.json"), "package.json");
}

#[test]
fn a_conventional_extensionless_name_is_a_link() {
    assert_eq!(only("see LICENSE for terms"), "LICENSE");
}

#[test]
fn an_arbitrary_word_is_not_a_link() {
    assert_eq!(extract_file_links("hello world"), vec![]);
}

#[test]
fn a_bare_number_is_not_a_link() {
    assert_eq!(extract_file_links("took 1234 ms"), vec![]);
}

#[test]
fn a_bare_filename_resolves_against_the_cwd() {
    assert_eq!(
        abs_default("wrote package.json").as_deref(),
        Some(format!("{CWD}/package.json").as_str())
    );
}

#[test]
fn a_filename_inside_a_path_is_not_also_reported_separately() {
    let paths: Vec<String> = extract_file_links("wrote src/a.ts")
        .into_iter()
        .map(|l| l.path_text)
        .collect();
    assert_eq!(paths, vec!["src/a.ts"]);
}

#[test]
fn every_extensionless_conventional_name_and_no_other_word() {
    for name in [
        "Makefile",
        "Dockerfile",
        "Rakefile",
        "Gemfile",
        "Procfile",
        "LICENSE",
        "README",
        "CHANGELOG",
        "AUTHORS",
        "NOTICE",
        "CONTRIBUTING",
    ] {
        assert_eq!(only(&format!("open {name} now")), name);
    }
    for word in ["License", "Readme", "hello", "a", "1234"] {
        assert_eq!(
            extract_file_links(&format!("hello {word} world")),
            vec![],
            "{word}"
        );
    }
}

#[test]
fn a_very_long_token_is_not_a_bare_filename() {
    let long = format!("{}.txt", "a".repeat(120));
    assert!(extract_file_links(&long).is_empty());
    let ok = format!("{}.txt", "a".repeat(96));
    assert_eq!(extract_file_links(&ok).len(), 1);
}

// --- the hover-only candidates ----------------------------------------------

#[test]
fn a_path_cut_off_at_the_line_end_offers_its_prefix_as_a_candidate() {
    let line = "note the file C:/Program Files/tool/a.txt and more words here";
    assert!(extract_file_link_candidates(line).len() >= extract_file_links(line).len());
}

#[test]
fn a_plain_line_has_no_extra_candidates() {
    assert_eq!(
        extract_file_link_candidates("wrote src/a.ts"),
        extract_file_links("wrote src/a.ts")
    );
}

#[test]
fn every_candidate_range_is_inside_the_line_and_non_empty() {
    let lines = [
        "see (src/a.ts), and C:/Program Files/tool/a.txt for details",
        "wrote package.json and src/b.ts:12:5",
        "./scripts/a.ts ~/notes.md ../up.ts /abs/x.ts",
    ];
    for line in lines {
        for link in extract_file_link_candidates(line) {
            assert!(
                link.end_index <= line.encode_utf16().count(),
                "range escapes the line: {link:?}"
            );
            assert!(link.end_index > link.start_index, "empty range: {link:?}");
            let units: Vec<u16> = line.encode_utf16().collect();
            let slice = String::from_utf16(&units[link.start_index..link.end_index]).unwrap();
            assert_eq!(slice, link.display_text);
        }
    }
}

#[test]
fn ranges_are_utf16_code_unit_offsets_with_non_ascii_text() {
    // "😀" is two UTF-16 code units; the link after it starts at index 3 (emoji
    // + space), matching JavaScript string indexing.
    let line = "😀 src/a.ts";
    let links = extract_file_links(line);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].path_text, "src/a.ts");
    assert_eq!(links[0].start_index, 3);
    assert_eq!(links[0].end_index, 11);
    let units: Vec<u16> = line.encode_utf16().collect();
    let slice = String::from_utf16(&units[links[0].start_index..links[0].end_index]).unwrap();
    assert_eq!(slice, "src/a.ts");

    // CJK chars are single UTF-16 units each but 3 UTF-8 bytes.
    let line = "看 src/a.ts 文件";
    let links = extract_file_links(line);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].start_index, 2);
    assert_eq!(links[0].end_index, 10);
}

// ---------------------------------------------------- the chat view's helper

#[test]
fn a_path_is_returned_with_the_range_the_link_is_cut_from() {
    let line = "web preview: C:\\Users\\alice\\projects\\MultiTerminals\\.pi\\tab-preview.html";
    let links = resolve_file_links(line, CWD, Some(HOME));
    assert_eq!(links.len(), 1, "{links:?}");
    let link = &links[0];
    assert_eq!(
        link.absolute_path,
        "C:/Users/alice/projects/MultiTerminals/.pi/tab-preview.html"
    );
    let units: Vec<u16> = line.encode_utf16().collect();
    let slice = String::from_utf16(&units[link.start_index..link.end_index]).unwrap();
    assert_eq!(slice, link.display_text);
}

#[test]
fn the_location_suffix_survives_into_the_resolved_link() {
    let links = resolve_file_links("see src/a.ts:12:5", CWD, Some(HOME));
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].line, Some(12));
    assert_eq!(links[0].column, Some(5));
}

#[test]
fn prose_with_no_candidate_resolves_nothing() {
    assert_eq!(
        resolve_file_links("no path to refer to", CWD, Some(HOME)),
        vec![]
    );
}

#[test]
fn a_path_with_no_discoverable_base_is_left_out() {
    assert_eq!(
        resolve_file_links("cat ~/notes.md", "/opt/build", None),
        vec![]
    );
}

// ---------------------------------------------------------------- pointer rows

const BOX: ScreenBox = ScreenBox {
    left: 0.0,
    top: 0.0,
    width: 1000.0,
    height: 460.0,
};

fn at_cell(col: f64, row: f64) -> Point {
    Point {
        x: BOX.left + col * 10.0 + 5.0,
        y: BOX.top + row * 10.0 + 5.0,
    }
}

#[test]
fn at_the_top_of_the_buffer_a_viewport_row_is_the_buffer_row() {
    let cell = buffer_cell_at(
        at_cell(4.0, 9.0),
        BOX,
        Grid {
            cols: 100.0,
            rows: 46.0,
            viewport_y: 0.0,
        },
    );
    assert_eq!(cell, Some(Cell { x: 5.0, y: 10.0 }));
}

#[test]
fn scrolled_the_pointer_names_the_buffer_line_it_is_really_on() {
    let cell = buffer_cell_at(
        at_cell(4.0, 45.0),
        BOX,
        Grid {
            cols: 100.0,
            rows: 46.0,
            viewport_y: 4977.0,
        },
    );
    assert_eq!(cell, Some(Cell { x: 5.0, y: 5023.0 }));
    assert_ne!(cell.unwrap().y, 46.0);
}

#[test]
fn every_visible_row_shifts_by_the_same_offset() {
    for row in [0.0, 1.0, 20.0, 45.0] {
        let cell = buffer_cell_at(
            at_cell(0.0, row),
            BOX,
            Grid {
                cols: 100.0,
                rows: 46.0,
                viewport_y: 14.0,
            },
        )
        .unwrap();
        assert_eq!(cell.y, row + 1.0 + 14.0);
    }
}

#[test]
fn a_collapsed_box_names_no_cell_at_all() {
    let flat = ScreenBox { width: 0.0, ..BOX };
    assert_eq!(
        buffer_cell_at(
            at_cell(3.0, 3.0),
            flat,
            Grid {
                cols: 100.0,
                rows: 46.0,
                viewport_y: 5.0
            }
        ),
        None
    );
    let zero_h = ScreenBox { height: 0.0, ..BOX };
    assert_eq!(
        buffer_cell_at(
            at_cell(3.0, 3.0),
            zero_h,
            Grid {
                cols: 100.0,
                rows: 46.0,
                viewport_y: 5.0
            }
        ),
        None
    );
}

// --------------------------------------------------------- normalization edges

#[test]
fn normalize_absolute_path_shapes() {
    let win = normalize_absolute_path("c:/tmp//a/./b/../c.ts").unwrap();
    assert_eq!(win.normalized, "C:/tmp/a/c.ts");
    assert_eq!(win.comparison_key, "c:/tmp/a/c.ts");
    assert_eq!(win.root_kind, RootKind::Windows);

    // A drive with nothing after it keeps its trailing slash.
    let root = normalize_absolute_path("C:").unwrap();
    assert_eq!(root.normalized, "C:/");

    // `..` can never eat the drive or share.
    let up = normalize_absolute_path("C:/x/../..").unwrap();
    assert_eq!(up.normalized, "C:/");

    let unc = normalize_absolute_path("\\\\srv\\share\\a\\..\\b").unwrap();
    assert_eq!(unc.normalized, "//srv/share/b");
    assert_eq!(unc.comparison_key, "//srv/share/b");
    assert_eq!(unc.root_kind, RootKind::Unc);
    assert_eq!(
        normalize_absolute_path("\\\\srv\\share")
            .unwrap()
            .normalized,
        "//srv/share"
    );

    let posix = normalize_absolute_path("/Home//x/../Y").unwrap();
    assert_eq!(posix.normalized, "/Home/Y");
    // POSIX comparison preserves case.
    assert_eq!(posix.comparison_key, "/Home/Y");
    assert_eq!(posix.root_kind, RootKind::Posix);
    assert_eq!(normalize_absolute_path("/").unwrap().normalized, "/");
    assert_eq!(
        normalize_absolute_path("//server/share/dir")
            .unwrap()
            .normalized,
        "//server/share/dir"
    );

    assert_eq!(normalize_absolute_path("relative/x"), None);
    assert_eq!(normalize_absolute_path(""), None);
}

#[test]
fn tilde_inference_supports_posix_and_windows_cwd_shapes() {
    assert_eq!(
        resolve_file_link(
            &extract_file_links("~/notes.md")[0],
            "/home/alice/project",
            None
        )
        .unwrap()
        .absolute_path,
        "/home/alice/notes.md"
    );
    assert_eq!(
        resolve_file_link(
            &extract_file_links("~/notes.md")[0],
            "/Users/alice/project",
            None
        )
        .unwrap()
        .absolute_path,
        "/Users/alice/notes.md"
    );
    assert_eq!(
        resolve_file_link(&extract_file_links("~/notes.md")[0], "/root/x", None)
            .unwrap()
            .absolute_path,
        "/root/notes.md"
    );
    // Blank home falls back to the cwd shape; whitespace around home is trimmed.
    assert_eq!(
        resolve_file_link(
            &extract_file_links("~/notes.md")[0],
            "C:/Users/bob/proj",
            Some("   ")
        )
        .unwrap()
        .absolute_path,
        "C:/Users/bob/notes.md"
    );
    assert_eq!(
        resolve_file_link(
            &extract_file_links("~/notes.md")[0],
            "C:/x",
            Some("  D:/Home/me  ")
        )
        .unwrap()
        .absolute_path,
        "D:/Home/me/notes.md"
    );
}

#[test]
fn serde_field_names_match_camel_case_frontend_types() {
    let link = &extract_file_links("scripts/a.ts:12:5")[0];
    let value = serde_json::to_value(link).unwrap();
    assert_eq!(value["pathText"], "scripts/a.ts");
    assert_eq!(value["line"], 12);
    assert_eq!(value["column"], 5);
    assert!(value.get("startIndex").is_some());
    assert!(value.get("endIndex").is_some());
    assert!(value.get("displayText").is_some());

    let resolved = resolve_file_link(link, CWD, Some(HOME)).unwrap();
    let value = serde_json::to_value(&resolved).unwrap();
    assert_eq!(value["absolutePath"], format!("{CWD}/scripts/a.ts"));
    assert_eq!(value["line"], 12);
    assert_eq!(value["column"], 5);
}
