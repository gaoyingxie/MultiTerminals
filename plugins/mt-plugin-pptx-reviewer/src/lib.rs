//! Pure UI-agnostic host logic for the Presentation Reviewer (`.pptx` review).
//!
//! Covers document validation and project-ownership matching, per-file comment
//! persistence under `%APPDATA%\MultiTerminals\pptx-review\`, Markdown review
//! prompt construction, and target ordering/default-selection rules.

pub mod document;
pub mod model;
pub mod prompt;
pub mod storage;
pub mod targets;

pub use document::{
    has_zip_magic, is_supported_extension, normalize_path_key, resolve_document_identity,
    validate_document_bytes, validate_document_path, DocumentIdentity, ProjectInfo,
    MAX_DOCUMENT_BYTES, SUPPORTED_EXTENSIONS,
};
pub use model::{
    clean_comment_values, CommentNode, RectNorm, ReviewComment, ReviewTarget, ReviewTargetKind,
    SendReviewInput, MAX_COMMENTS, MAX_PATH_CHARS, MAX_SEND_COMMENTS, MAX_TEXT_CHARS,
};
pub use prompt::{build_review_prompt, PromptRequest};
pub use storage::{
    load_comments, load_comments_in, review_dir, save_comments, save_comments_in,
    storage_file_path, StoredComments, MAX_LEDGER_BYTES,
};
pub use targets::{
    build_target_list, order_chat_targets, order_terminal_targets, preferred_target_key,
    ChatTargetCandidate, NewAgentOption, TargetListResult, TerminalTargetCandidate,
};
