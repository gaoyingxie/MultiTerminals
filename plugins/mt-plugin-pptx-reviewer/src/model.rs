//! Data types and validation limits for Presentation Reviewer comments, targets
//! and RPC payloads.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Maximum number of comments stored for a single presentation file.
pub const MAX_COMMENTS: usize = 2000;
/// Maximum number of comments sent in one review instruction.
pub const MAX_SEND_COMMENTS: usize = 500;
/// Maximum character length of one comment's text.
pub const MAX_TEXT_CHARS: usize = 8000;
/// Maximum character length of a file path or hint in a review request.
pub const MAX_PATH_CHARS: usize = 2000;
/// Maximum character length of a file label.
pub const MAX_FILE_LABEL_CHARS: usize = 200;

/// Normalized bounding rectangle on a slide (`0.0..=1.0`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct RectNorm {
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
    #[serde(default)]
    pub w: f64,
    #[serde(default)]
    pub h: f64,
}

/// Summary of one slide element attached to a comment.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentNode {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, rename = "type")]
    pub node_type: Option<String>,
    #[serde(default)]
    pub text_preview: Option<String>,
}

/// Wire shape of a comment passed into `sendReview` / `build_review_prompt`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewComment {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub number: usize,
    pub slide_index: usize,
    pub mode: String,
    #[serde(default)]
    pub node: Option<CommentNode>,
    #[serde(default)]
    pub elements: Vec<CommentNode>,
    #[serde(default)]
    pub rect_norm: RectNorm,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub element_changed: bool,
}

/// Delivery kind for a review target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewTargetKind {
    Chat,
    Terminal,
    New,
}

/// A selectable delivery target displayed in the Review panel picker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewTarget {
    pub target_key: String,
    pub kind: ReviewTargetKind,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_id: Option<String>,
    pub title: String,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    pub group_label: String,
    #[serde(default)]
    pub detail: String,
}

/// Target selector carried in a `sendReview` RPC payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetSelection {
    pub kind: ReviewTargetKind,
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
}

/// Parsed `sendReview` RPC request payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendReviewInput {
    #[serde(default)]
    pub target: Option<TargetSelection>,
    #[serde(default)]
    pub terminal_id: Option<String>,
    #[serde(default)]
    pub file_label: Option<String>,
    #[serde(default)]
    pub relative_path: Option<String>,
    #[serde(default)]
    pub matched: Option<bool>,
    #[serde(default)]
    pub file_key: Option<String>,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub comments: Vec<Value>,
}

impl SendReviewInput {
    /// Resolve the explicit target selection, supporting the legacy `terminalId` fallback.
    pub fn resolved_target(&self) -> Result<(ReviewTargetKind, String), String> {
        if let Some(target) = &self.target {
            let id = target.id.trim();
            if id.is_empty() || id.len() > 200 {
                return Err("Missing valid send target".to_string());
            }
            return Ok((target.kind, id.to_string()));
        }
        if let Some(tid) = self.terminal_id.as_deref().map(str::trim) {
            if !tid.is_empty() && tid.len() <= 200 {
                return Ok((ReviewTargetKind::Terminal, tid.to_string()));
            }
        }
        Err("Missing send target".to_string())
    }
}

/// Truncate a string to at most `max_chars` Unicode scalar values.
pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

/// Validate and clamp an incoming JSON array of stored comments.
///
/// Preserves arbitrary editor metadata fields so the frontend store round-trips
/// losslessly while enforcing count (`MAX_COMMENTS`) and comment text length
/// (`MAX_TEXT_CHARS`) limits.
pub fn clean_comment_values(raw: &[Value], max_count: usize) -> Result<Vec<Value>, String> {
    if raw.len() > max_count {
        return Err(if max_count == MAX_SEND_COMMENTS {
            "Too many comments to send at once".to_string()
        } else {
            "Too many comments".to_string()
        });
    }
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let mut cleaned = obj.clone();
        let text = cleaned
            .get("text")
            .and_then(Value::as_str)
            .map(|s| truncate_chars(s, MAX_TEXT_CHARS))
            .unwrap_or_default();
        cleaned.insert("text".to_string(), Value::String(text));
        out.push(Value::Object(cleaned));
    }
    Ok(out)
}

/// Parse validated comment JSON values into typed [`ReviewComment`] items for sending.
///
/// Drops resolved comments defensively if any slip into a send payload, and
/// rejects unknown comment modes or empty send lists.
pub fn parse_send_comments(raw: &[Value]) -> Result<Vec<ReviewComment>, String> {
    let cleaned = clean_comment_values(raw, MAX_SEND_COMMENTS)?;
    let mut out = Vec::with_capacity(cleaned.len());
    for (idx, val) in cleaned.into_iter().enumerate() {
        let mut comment: ReviewComment = serde_json::from_value(val)
            .map_err(|err| format!("Invalid comment data: {err}"))?;
        if comment.status.as_deref() == Some("resolved") {
            continue;
        }
        if comment.mode != "element" && comment.mode != "area" {
            return Err(format!("unknown comment mode: {}", comment.mode));
        }
        if comment.number == 0 {
            comment.number = idx + 1;
        }
        out.push(comment);
    }
    if out.is_empty() {
        return Err("No comments to send".to_string());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn clean_comment_values_enforces_count_and_clamps_text() {
        let long_text = "a".repeat(MAX_TEXT_CHARS + 50);
        let raw = vec![json!({ "id": "c1", "text": long_text, "extra": 42 })];
        let cleaned = clean_comment_values(&raw, MAX_COMMENTS).expect("clean");
        assert_eq!(cleaned.len(), 1);
        assert_eq!(
            cleaned[0]["text"].as_str().map(|s| s.chars().count()),
            Some(MAX_TEXT_CHARS)
        );
        assert_eq!(cleaned[0]["extra"], 42);

        let too_many = vec![json!({ "text": "x" }); MAX_COMMENTS + 1];
        assert!(clean_comment_values(&too_many, MAX_COMMENTS).is_err());
    }

    #[test]
    fn parse_send_comments_filters_resolved_and_rejects_bad_mode() {
        let raw = vec![
            json!({
                "id": "1",
                "number": 1,
                "slideIndex": 0,
                "mode": "element",
                "rectNorm": { "x": 0.1, "y": 0.1, "w": 0.2, "h": 0.2 },
                "text": "fix",
                "status": "resolved"
            }),
            json!({
                "id": "2",
                "number": 2,
                "slideIndex": 1,
                "mode": "element",
                "rectNorm": { "x": 0.1, "y": 0.1, "w": 0.2, "h": 0.2 },
                "text": "keep",
                "status": "pending"
            }),
        ];
        let parsed = parse_send_comments(&raw).expect("parsed");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].number, 2);

        let bad_mode = vec![json!({
            "number": 1,
            "slideIndex": 0,
            "mode": "text",
            "rectNorm": { "x": 0.0, "y": 0.0, "w": 0.1, "h": 0.1 },
            "text": "oops"
        })];
        assert!(parse_send_comments(&bad_mode).is_err());
    }
}
