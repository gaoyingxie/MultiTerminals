//! Markdown review instruction builder, ported from `orca-pptx-reviewer/worker/prompt.mjs`
//! and adapted for MultiTerminals' conversation delivery model.

use super::model::{
    truncate_chars, CommentNode, ReviewComment, MAX_FILE_LABEL_CHARS, MAX_PATH_CHARS,
    MAX_SEND_COMMENTS, MAX_TEXT_CHARS,
};

const ELEMENT_LIST_LIMIT: usize = 8;
const EXCERPT_LIMIT: usize = 160;
const NAME_LIMIT: usize = 60;
pub const MAX_PROMPT_COMMENT_CHARS: usize = 32_000;

/// Inputs to [`build_review_prompt`].
#[derive(Debug, Clone)]
pub struct PromptRequest<'a> {
    pub file_label: &'a str,
    pub relative_path: &'a str,
    pub matched: bool,
    pub comments: &'a [ReviewComment],
}

fn pct(value: f64) -> String {
    let finite = if value.is_finite() { value } else { 0.0 };
    format!("{:.1}%", finite * 100.0)
}

/// Strip C0 (`0x00..=0x1f`), DEL (`0x7f`) and C1 (`0x80..=0x9f`) control characters,
/// including ESC (`0x1b`) and CSI (`0x9b`), so untrusted shape metadata or comment
/// text can never smuggle terminal escape sequences into a review prompt.
/// Line breaks become `\n` when `keep_newlines` is true, otherwise a plain space.
fn strip_controls(text: &str, keep_newlines: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\n' if keep_newlines => out.push('\n'),
            '\r' | '\n' | '\t' => out.push(' '),
            '\u{0}'..='\u{1f}' | '\u{7f}' | '\u{80}'..='\u{9f}' => {}
            _ => out.push(ch),
        }
    }
    out
}

fn clean(text: &str, limit: usize) -> String {
    let normalized = text.replace("\r\n", "\n");
    let safe = strip_controls(&normalized, true);
    truncate_chars(safe.trim(), limit)
}

fn inline(text: &str, limit: usize) -> String {
    let safe = strip_controls(text, false);
    let collapsed = safe.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, limit)
}

/// Shape ids stay single-line: embedded newlines/CR become spaces and all control
/// characters (especially ESC) are removed.
fn clean_id(text: &str) -> String {
    strip_controls(text, false)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn quote(text: &str) -> String {
    format!("\"{}\"", inline(text, EXCERPT_LIMIT))
}

fn type_name(node_type: Option<&str>) -> &'static str {
    match node_type.unwrap_or("") {
        "shape" => "Shape",
        "picture" => "Picture",
        "table" => "Table",
        "chart" => "Chart",
        "group" => "Group",
        _ => "Element",
    }
}

/// `Shape "Revenue" (id 5, text "Revenue")`, with empty parts omitted.
fn describe_element(node: Option<&CommentNode>) -> String {
    let Some(node) = node else {
        return "Element (unknown)".to_string();
    };
    let kind = type_name(node.node_type.as_deref());
    let name = node
        .name
        .as_deref()
        .map(|s| inline(s, NAME_LIMIT))
        .unwrap_or_default();
    let mut details = Vec::new();
    if let Some(id) = node.id.as_deref().map(clean_id).filter(|s| !s.is_empty()) {
        details.push(format!("id {id}"));
    }
    let text = node
        .text_preview
        .as_deref()
        .map(|s| inline(s, EXCERPT_LIMIT))
        .unwrap_or_default();
    if !text.is_empty() && text != name {
        details.push(format!("text {}", quote(&text)));
    }
    let headline = if name.is_empty() {
        kind.to_string()
    } else {
        format!("{kind} {}", quote(&name))
    };
    if details.is_empty() {
        headline
    } else {
        format!("{headline} ({})", details.join(", "))
    }
}

fn element_lines(elements: &[CommentNode]) -> Vec<String> {
    if elements.is_empty() {
        return vec![
            "- Elements in the selection: none identified; the area itself is the target"
                .to_string(),
        ];
    }
    let mut lines = vec!["- Elements in the selection:".to_string()];
    for node in elements.iter().take(ELEMENT_LIST_LIMIT) {
        lines.push(format!("  - {}", describe_element(Some(node))));
    }
    if elements.len() > ELEMENT_LIST_LIMIT {
        lines.push(format!(
            "  - … and {} more",
            elements.len() - ELEMENT_LIST_LIMIT
        ));
    }
    lines
}

fn comment_block(comment: &ReviewComment) -> Result<String, String> {
    let tag = match comment.mode.as_str() {
        "element" => "Element",
        "area" => "Area",
        other => return Err(format!("unknown comment mode: {other}")),
    };
    let slide = comment.slide_index + 1;
    let mut lines = vec![format!("## Slide {slide} · #{} · [{tag}]", comment.number)];
    if comment.mode == "element" {
        lines.push(format!("- Element: {}", describe_element(comment.node.as_ref())));
    } else {
        lines.extend(element_lines(&comment.elements));
    }
    let rect = comment.rect_norm;
    let label = if comment.mode == "element" {
        "Position on slide"
    } else {
        "Selection on slide"
    };
    lines.push(format!(
        "- {label}: x {}, y {}, w {}, h {} (normalized, 0..1 of the slide)",
        pct(rect.x),
        pct(rect.y),
        pct(rect.w),
        pct(rect.h)
    ));
    if comment.element_changed {
        lines.push(
            "- Note: the element could not be found again after the file changed; the position above is the last known one"
                .to_string(),
        );
    }
    let body = clean(&comment.text, MAX_TEXT_CHARS);
    lines.push(String::new());
    lines.push("Comment:".to_string());
    lines.push(if body.is_empty() {
        "(no text)".to_string()
    } else {
        body
    });
    Ok(lines.join("\n"))
}

/// Build one structured Markdown instruction for an agent session or terminal.
pub fn build_review_prompt(req: &PromptRequest<'_>) -> Result<String, String> {
    if req.comments.is_empty() {
        return Err("No comments to send".to_string());
    }
    if req.comments.len() > MAX_SEND_COMMENTS {
        return Err("Too many comments to send at once".to_string());
    }
    let path = clean(req.relative_path, MAX_PATH_CHARS);
    if req.matched && path.is_empty() {
        return Err("Missing presentation path; cannot send comments".to_string());
    }

    let mut ordered: Vec<&ReviewComment> = req.comments.iter().collect();
    ordered.sort_by_key(|c| (c.slide_index, c.number));

    let label = clean(req.file_label, MAX_FILE_LABEL_CHARS);
    let derived_name = if !label.is_empty() {
        label
    } else if !path.is_empty() {
        path.rsplit(['/', '\\'])
            .next()
            .unwrap_or("Current presentation")
            .to_string()
    } else {
        "Current presentation".to_string()
    };

    let location = if !path.is_empty() {
        if req.matched {
            format!("- Path: `{path}` (relative to the workspace root)")
        } else {
            format!("- Path: `{path}`")
        }
    } else {
        "- Path: unknown — could not match a file in the current project; this is the presentation the user opened in the MultiTerminals Presentation Reviewer window. Confirm the file path from the conversation context or ask the user.".to_string()
    };

    let header = [
        "# Presentation review".to_string(),
        String::new(),
        "Apply the review comments below to the PowerPoint file. Comments are numbered as on the reviewer's canvas, and each one records the slide and the position it was written at.".to_string(),
        String::new(),
        format!("- File: `{derived_name}`"),
        location,
        format!("- Comments: {}", ordered.len()),
    ]
    .join("\n");

    let mut blocks = Vec::with_capacity(ordered.len());
    let (mut used_chars, mut omitted) = (0usize, 0usize);
    for (idx, comment) in ordered.iter().enumerate() {
        let block = comment_block(comment)?;
        let sep = if blocks.is_empty() { 0 } else { 2 };
        if blocks.len() > 0 && used_chars + sep + block.chars().count() > MAX_PROMPT_COMMENT_CHARS { omitted = ordered.len() - idx; break; }
        used_chars += sep + block.chars().count();
        blocks.push(block);
    }
    if omitted > 0 { blocks.push(format!("_... {omitted} more comment(s) omitted: comment budget exceeded_")); }

    let edit_target = if !path.is_empty() {
        format!("`{path}`")
    } else {
        "the presentation the user is reviewing (open in the Presentation Reviewer window)"
            .to_string()
    };

    let instructions = [
        "## Instructions".to_string(),
        String::new(),
        format!(
            "1. Edit {edit_target} in place with the tools available in this workspace (for example python-pptx), changing only what the comments ask. Keep every other slide, shape and speaker note intact, and leave the file a valid PowerPoint package."
        ),
        "2. After saving, validate the presentation with whatever pptx validation this workspace makes available (for example the `pptx` skill's validation, a python-pptx / OOXML structure check, or another package check), and re-render or re-open it to confirm the layout and the file integrity. Fix anything that fails.".to_string(),
        "3. These instructions come from the read-only MultiTerminals Presentation Reviewer window, which cannot receive replies or orchestration messages: report your changes directly in the current conversation so the user sees them.".to_string(),
        "4. Reply with what you changed for each numbered comment, and list any comment you could not apply.".to_string(),
    ]
    .join("\n");

    let mut sections = Vec::with_capacity(blocks.len() + 2);
    sections.push(header);
    sections.extend(blocks);
    sections.push(instructions);
    Ok(sections.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::RectNorm;

    fn element_comment() -> ReviewComment {
        ReviewComment {
            id: Some("c2".into()),
            number: 2,
            slide_index: 1,
            mode: "element".into(),
            node: Some(CommentNode {
                id: Some("5".into()),
                name: Some("Title 2".into()),
                node_type: Some("shape".into()),
                text_preview: Some("Revenue".into()),
            }),
            elements: Vec::new(),
            rect_norm: RectNorm {
                x: 0.05,
                y: 0.03,
                w: 0.5,
                h: 0.1,
            },
            text: "Rename the title".into(),
            status: Some("pending".into()),
            element_changed: false,
        }
    }

    fn area_comment() -> ReviewComment {
        ReviewComment {
            id: Some("c1".into()),
            number: 1,
            slide_index: 0,
            mode: "area".into(),
            node: None,
            elements: vec![
                CommentNode {
                    id: Some("7".into()),
                    name: Some("Table 1".into()),
                    node_type: Some("table".into()),
                    text_preview: Some("Region Q3".into()),
                },
                CommentNode {
                    id: Some("8".into()),
                    name: None,
                    node_type: Some("chart".into()),
                    text_preview: Some(String::new()),
                },
            ],
            rect_norm: RectNorm {
                x: 0.1,
                y: 0.2,
                w: 0.3,
                h: 0.4,
            },
            text: "This color scheme is too dark".into(),
            status: Some("pending".into()),
            element_changed: false,
        }
    }

    #[test]
    fn prompt_orders_comments_and_formats_modes_and_positions() {
        let comments = vec![element_comment(), area_comment()];
        let prompt = build_review_prompt(&PromptRequest {
            file_label: "quarterly.pptx",
            relative_path: "decks/quarterly.pptx",
            matched: true,
            comments: &comments,
        })
        .expect("prompt");

        assert!(prompt.starts_with("# Presentation review"));
        assert!(prompt.contains("- File: `quarterly.pptx`"));
        assert!(prompt.contains("- Path: `decks/quarterly.pptx` (relative to the workspace root)"));
        assert!(prompt.contains("- Comments: 2"));
        assert!(prompt.contains("## Slide 1 · #1 · [Area]"));
        assert!(prompt.contains("## Slide 2 · #2 · [Element]"));
        let idx1 = prompt.find("## Slide 1 · #1").expect("slide 1");
        let idx2 = prompt.find("## Slide 2 · #2").expect("slide 2");
        assert!(idx1 < idx2);
        assert!(prompt.contains("Selection on slide: x 10.0%, y 20.0%, w 30.0%, h 40.0%"));
        assert!(prompt.contains("Position on slide: x 5.0%, y 3.0%, w 50.0%, h 10.0%"));
        assert!(prompt.contains("- Element: Shape \"Title 2\" (id 5, text \"Revenue\")"));
        assert!(prompt.contains("- Table \"Table 1\" (id 7, text \"Region Q3\")"));
        assert!(prompt.contains("- Chart (id 8)"));
        assert!(prompt.contains("Comment:\nRename the title"));
        assert!(prompt.contains("Comment:\nThis color scheme is too dark"));
        assert!(prompt.contains("cannot receive replies or orchestration messages"));
        assert!(prompt.contains("directly in the current conversation"));
        assert!(!prompt.contains("orca orchestration reply"));
    }

    #[test]
    fn truncates_long_element_list_and_marks_changed_element() {
        let elements: Vec<CommentNode> = (1..=11)
            .map(|i| CommentNode {
                id: Some(i.to_string()),
                name: Some(format!("Shape {i}")),
                node_type: Some("shape".into()),
                text_preview: Some(format!("Element {i}")),
            })
            .collect();
        let comments = vec![ReviewComment {
            id: None,
            number: 1,
            slide_index: 0,
            mode: "area".into(),
            node: None,
            elements,
            rect_norm: RectNorm {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
            },
            text: "Check this area".into(),
            status: None,
            element_changed: true,
        }];
        let prompt = build_review_prompt(&PromptRequest {
            file_label: "deck.pptx",
            relative_path: "deck.pptx",
            matched: true,
            comments: &comments,
        })
        .expect("prompt");
        assert!(prompt.contains("Shape \"Shape 8\""));
        assert!(prompt.contains("… and 3 more"));
        assert!(prompt.contains("could not be found again after the file changed"));
    }

    #[test]
    fn handles_outside_project_absolute_path_and_unknown_fallback() {
        let comments = vec![element_comment()];
        let abs = build_review_prompt(&PromptRequest {
            file_label: "quarterly.pptx",
            relative_path: "D:/work/quarterly.pptx",
            matched: false,
            comments: &comments,
        })
        .expect("abs prompt");
        assert!(abs.contains("- Path: `D:/work/quarterly.pptx`\n"));
        assert!(!abs.contains("relative to the workspace root"));

        let unknown = build_review_prompt(&PromptRequest {
            file_label: "",
            relative_path: "",
            matched: false,
            comments: &comments,
        })
        .expect("unknown prompt");
        assert!(unknown.contains("- File: `Current presentation`"));
        assert!(unknown.contains("- Path: unknown"));

        assert!(build_review_prompt(&PromptRequest {
            file_label: "x.pptx",
            relative_path: "",
            matched: true,
            comments: &comments,
        })
        .is_err());
        assert!(build_review_prompt(&PromptRequest {
            file_label: "x.pptx",
            relative_path: "x.pptx",
            matched: true,
            comments: &[],
        })
        .is_err());
    }

    #[test]
    fn strips_escape_and_control_characters_from_shape_ids_and_comment_text() {
        let mut evil = element_comment();
        evil.node = Some(CommentNode {
            id: Some("5\x1b[201~\necho PWNED\r\n\x1b[200~\u{7}\u{7f}\u{9b}31m".into()),
            name: Some("Ti\x1btle\u{7} 1".into()),
            node_type: Some("shape".into()),
            text_preview: Some("Pre\x1b[31mview".into()),
        });
        evil.text = "Adjust \x1b[201~\necho PWNED\n\x1b[200~ font\u{7}\u{7f}\u{85} now\r".into();
        let mut evil_area = area_comment();
        evil_area.elements[0].id = Some("7\r\nInjected\nLine".into());

        let prompt = build_review_prompt(&PromptRequest {
            file_label: "quar\x1bterly.pptx",
            relative_path: "decks/\x1b[201~quarterly.pptx",
            matched: true,
            comments: &[evil_area, evil],
        })
        .expect("prompt");

        for bad in ['\x1b', '\u{7}', '\u{7f}', '\u{85}', '\u{9b}', '\r'] {
            assert!(!prompt.contains(bad), "prompt leaked control {bad:?}: {prompt}");
        }
        // Newlines inside an id must not split `id ...` onto extra lines.
        let element_line = prompt
            .lines()
            .find(|l| l.starts_with("- Element:"))
            .expect("element line");
        assert!(element_line.contains("id 5[201~ echo PWNED [200~31m"), "{element_line}");
        assert!(element_line.contains("Pre[31mview"), "{element_line}");
        assert!(!prompt.lines().any(|l| l.starts_with("7 Injected")), "{prompt}");
        assert!(prompt.contains("id 7 Injected Line"), "{prompt}");
        // Comment body newlines are preserved, ESC sequences are gone.
        assert!(prompt.contains("Comment:\nAdjust [201~\necho PWNED\n[200~ font now"), "{prompt}");
    }

    #[test]
    fn comment_list_stays_under_total_prompt_budget_and_marks_omissions() {
        let make = |number: usize, size: usize| ReviewComment {
            id: Some(format!("c{number}")),
            number,
            slide_index: 0,
            mode: "element".into(),
            node: Some(CommentNode {
                id: Some(number.to_string()),
                name: Some(format!("Shape {number}")),
                node_type: Some("shape".into()),
                text_preview: Some(format!("Text {number}")),
            }),
            elements: Vec::new(),
            rect_norm: RectNorm { x: 0.0, y: 0.0, w: 1.0, h: 1.0 },
            text: "z".repeat(size),
            status: None,
            element_changed: false,
        };
        let small = vec![make(1, 100)];
        let prompt = build_review_prompt(&PromptRequest {
            file_label: "deck.pptx",
            relative_path: "deck.pptx",
            matched: true,
            comments: &small,
        })
        .expect("small prompt");
        assert!(!prompt.contains("more comment(s) omitted"));
        assert!(prompt.contains("- Comments: 1"));

        let comments: Vec<ReviewComment> = (1..=6).map(|n| make(n, MAX_TEXT_CHARS)).collect();
        let prompt = build_review_prompt(&PromptRequest {
            file_label: "deck.pptx",
            relative_path: "deck.pptx",
            matched: true,
            comments: &comments,
        })
        .expect("bounded prompt");
        assert!(prompt.contains("- Comments: 6"));
        assert!(prompt.contains("more comment(s) omitted: comment budget exceeded"));
        let comment_section = prompt.split("## Instructions").next().unwrap_or(&prompt);
        assert!(
            comment_section.len() <= MAX_PROMPT_COMMENT_CHARS + 1_500,
            "comment section should stay close to budget (got {})",
            comment_section.len()
        );
    }
}
