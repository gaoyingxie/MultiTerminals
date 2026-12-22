//! Ported from `tests/test-chat-visuals.ts`.

use crate::view::visual::{
    is_valid_visual_filename, parse_visual_directive_line, MAX_VISUALS_PER_MESSAGE,
};

#[test]
fn visual_constants_and_filename_validation_match_oracle() {
    assert_eq!(MAX_VISUALS_PER_MESSAGE, 8);

    assert!(is_valid_visual_filename("chart.html"));
    assert!(is_valid_visual_filename("latency_p99-v2.1.html"));
    assert!(is_valid_visual_filename("A0.html"));

    let max_valid = format!("{}.html", "a".repeat(155));
    let too_long = format!("{}.html", "a".repeat(156));
    assert_eq!(max_valid.len(), 160);
    assert_eq!(too_long.len(), 161);
    assert!(is_valid_visual_filename(&max_valid));
    assert!(!is_valid_visual_filename(&too_long));

    for bad in [
        "../a.html",
        "a/../b.html",
        "a..b.html",
        "a/b.html",
        r"a\b.html",
        r"..\a.html",
    ] {
        assert!(!is_valid_visual_filename(bad), "expected {bad} rejected");
    }

    assert!(!is_valid_visual_filename(".hidden.html"));
    assert!(!is_valid_visual_filename(".html"));

    for bad in [
        "chart.htm",
        "chart.js",
        "chart.HTML",
        "chart.Html",
        "chart",
        "chart.html.txt",
    ] {
        assert!(!is_valid_visual_filename(bad), "expected {bad} rejected");
    }

    for bad in [
        "",
        " ",
        "my chart.html",
        "chart?.html",
        "chart#1.html",
        "chart:1.html",
        "图表.html",
    ] {
        assert!(!is_valid_visual_filename(bad), "expected {bad:?} rejected");
    }
}

#[test]
fn visual_directive_line_parsing_matches_oracle() {
    let d1 = parse_visual_directive_line(r#"::visual{file="chart.html" title="Latency Overview"}"#)
        .expect("parsed");
    assert_eq!(d1.file, "chart.html");
    assert_eq!(d1.title, "Latency Overview");

    let d2 = parse_visual_directive_line(r#"::orca-visual{file="graph.html" title="Call Graph"}"#)
        .expect("alias");
    assert_eq!(d2.file, "graph.html");
    assert_eq!(d2.title, "Call Graph");

    let d3 = parse_visual_directive_line(r#"::visual{title="Memory" file="mem-profile.html"}"#)
        .expect("reversed");
    assert_eq!(d3.file, "mem-profile.html");
    assert_eq!(d3.title, "Memory");

    let d4 = parse_visual_directive_line("::visual{file='cpu.html' title='CPU Usage'}").unwrap();
    assert_eq!(d4.file, "cpu.html");
    assert_eq!(d4.title, "CPU Usage");

    let d5 =
        parse_visual_directive_line(r#"::visual{file='cpu.html' title="CPU Usage"}"#).unwrap();
    assert_eq!(d5.file, "cpu.html");
    assert_eq!(d5.title, "CPU Usage");

    assert_eq!(
        parse_visual_directive_line(r#"::visual{file="only.html"}"#)
            .unwrap()
            .title,
        ""
    );
    assert_eq!(
        parse_visual_directive_line(r#"::visual{file="only.html" title="   "}"#)
            .unwrap()
            .title,
        ""
    );
    assert_eq!(
        parse_visual_directive_line(r#"::visual{file="only.html" title="  Trimmed  "}"#)
            .unwrap()
            .title,
        "Trimmed"
    );

    let esc1 = parse_visual_directive_line(
        r#"::visual{file="a.html" title="Say \"hi\" \'there\' \\ ok"}"#,
    )
    .unwrap();
    assert_eq!(esc1.title, r#"Say "hi" 'there' \ ok"#);

    let esc2 =
        parse_visual_directive_line(r"::visual{file='a.html' title='It\'s a \\ test'}").unwrap();
    assert_eq!(esc2.title, r"It's a \ test");

    let braces =
        parse_visual_directive_line(r#"::visual{file="set.html" title="Set {a, b} -> {c}"}"#)
            .unwrap();
    assert_eq!(braces.title, "Set {a, b} -> {c}");

    let ws = parse_visual_directive_line(
        "  \t ::visual{ \t file=\"chart.html\" \t title=\"Clean\" \t } \t ",
    )
    .unwrap();
    assert_eq!(ws.file, "chart.html");
    assert_eq!(ws.title, "Clean");

    for bad in [
        r#"::visual{file="../escape.html" title="Bad"}"#,
        r#"::visual{file=".hidden.html"}"#,
        r#"::visual{file="script.js"}"#,
        r#"::visual{file=""}"#,
        r#"::visual{title="No file"}"#,
        "::visual{}",
        r#"See ::visual{file="a.html"}"#,
        r#"::visual{file="a.html"} extra"#,
        r#"::visual{file="a.html"}."#,
        r#"::visual{file="a.html" garbage}"#,
        r#"::visual{file="a.html" unquoted=1}"#,
        r#"::visual{file="a.html"title="no-space"}"#,
        r#"::visual{file="a.html" title="unclosed}"#,
        r#"::visual{file="a.html""#,
        "::visual{file=\"a.html\"}\nsecond line",
        "::visual{file=\"a.html\"}\r",
    ] {
        assert_eq!(
            parse_visual_directive_line(bad),
            None,
            "expected {bad:?} to be rejected"
        );
    }
}
