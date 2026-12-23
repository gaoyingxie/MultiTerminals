//! Read-only transcript follower for terminal-owned Claude / Codex sessions.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FileSignature { pub exists: bool, pub len: u64, pub modified_ms: u64 }

impl FileSignature {
    pub fn missing() -> Self { Self::default() }
    pub fn from_meta(len: u64, modified_ms: u64) -> Self { Self { exists: true, len, modified_ms } }
    pub fn from_metadata(len: u64, modified: Option<SystemTime>) -> Self {
        let ms = modified.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64);
        Self::from_meta(len, ms)
    }
    pub fn label(&self) -> String { if self.exists { format!("{}:{}", self.len, self.modified_ms) } else { "missing".into() } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptPoll { Skip, Read { reset: bool } }

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TranscriptFollow {
    conversation_id: String,
    following: bool,
    signature: Option<FileSignature>,
    offset: u64,
    last_content_len: usize,
    last_content_hash: u64,
    has_content: bool,
}

impl TranscriptFollow {
    pub fn new() -> Self { Self::default() }
    pub fn is_following(&self) -> bool { self.following }
    pub fn conversation_id(&self) -> &str { &self.conversation_id }
    pub fn signature(&self) -> Option<FileSignature> { self.signature }
    pub fn offset(&self) -> u64 { self.offset }

    pub fn follow(&mut self, conversation_id: impl Into<String>) {
        let id = conversation_id.into();
        if self.conversation_id != id { self.reset(); self.conversation_id = id; }
        self.following = true;
    }
    pub fn rebind(&mut self, conversation_id: impl Into<String>) {
        let id = conversation_id.into();
        if self.conversation_id != id { self.reset(); self.conversation_id = id; self.following = true; }
    }
    pub fn close(&mut self) { self.following = false; self.conversation_id.clear(); self.reset(); }
    fn reset(&mut self) { self.signature = None; self.offset = 0; self.last_content_len = 0; self.last_content_hash = 0; self.has_content = false; }

    pub fn observe(&mut self, signature: FileSignature) -> TranscriptPoll {
        if self.signature == Some(signature) { return TranscriptPoll::Skip; }
        let rewritten = self.signature.is_some_and(|p| {
            p.exists && signature.exists && (signature.len < p.len || (signature.len == p.len && signature.modified_ms < p.modified_ms))
        });
        self.signature = Some(signature);
        if !signature.exists { self.offset = 0; return TranscriptPoll::Skip; }
        if rewritten { self.offset = 0; self.last_content_len = 0; self.last_content_hash = 0; self.has_content = false; }
        self.offset = signature.len;
        TranscriptPoll::Read { reset: rewritten }
    }

    pub fn accept_content(&mut self, content: &str) -> bool {
        let mut h = DefaultHasher::new();
        content.hash(&mut h);
        let hash = h.finish();
        if self.has_content && self.last_content_len == content.len() && self.last_content_hash == hash { return false; }
        self.last_content_len = content.len();
        self.last_content_hash = hash;
        self.has_content = true;
        true
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_labels_match_old_size_modified_shape() {
        let sig = FileSignature::from_meta(42, 1700);
        assert!(sig.exists);
        assert_eq!(sig.label(), "42:1700");
        assert_eq!(FileSignature::missing().label(), "missing");
        assert!(!FileSignature::missing().exists);
    }

    #[test]
    fn unchanged_signature_skips_read_and_missing_updates_once() {
        let mut follow = TranscriptFollow::new();
        follow.follow("conv-1");
        assert_eq!(follow.observe(FileSignature::missing()), TranscriptPoll::Skip);
        assert_eq!(follow.observe(FileSignature::missing()), TranscriptPoll::Skip);
        let sig = FileSignature::from_meta(10, 1);
        assert_eq!(follow.observe(sig), TranscriptPoll::Read { reset: false });
        assert_eq!(follow.observe(sig), TranscriptPoll::Skip);
        assert_eq!(follow.offset(), 10);
        assert_eq!(follow.conversation_id(), "conv-1");
        assert!(follow.is_following());
    }

    #[test]
    fn rewrite_to_shorter_file_resets_offset_and_dedupe() {
        let mut follow = TranscriptFollow::new();
        follow.follow("conv-1");
        assert_eq!(
            follow.observe(FileSignature::from_meta(100, 5)),
            TranscriptPoll::Read { reset: false }
        );
        assert!(follow.accept_content("first transcript"));
        assert!(!follow.accept_content("first transcript"));
        assert_eq!(
            follow.observe(FileSignature::from_meta(40, 9)),
            TranscriptPoll::Read { reset: true }
        );
        assert_eq!(follow.offset(), 40);
        // Same content after reset is accepted again because the rewrite reset dedupe.
        assert!(follow.accept_content("first transcript"));
    }

    #[test]
    fn append_only_change_reads_without_reset() {
        let mut follow = TranscriptFollow::new();
        follow.follow("conv-1");
        assert_eq!(
            follow.observe(FileSignature::from_meta(10, 1)),
            TranscriptPoll::Read { reset: false }
        );
        assert_eq!(
            follow.observe(FileSignature::from_meta(20, 2)),
            TranscriptPoll::Read { reset: false }
        );
        assert_eq!(follow.offset(), 20);
    }

    #[test]
    fn new_conversation_resets_and_close_clears() {
        let mut follow = TranscriptFollow::new();
        follow.follow("conv-1");
        follow.observe(FileSignature::from_meta(10, 1));
        assert!(follow.accept_content("rows"));
        follow.follow("conv-2");
        assert_eq!(follow.conversation_id(), "conv-2");
        assert_eq!(follow.offset(), 0);
        assert_eq!(follow.signature(), None);
        assert!(follow.accept_content("rows"));
        follow.close();
        assert!(!follow.is_following());
        assert_eq!(follow.conversation_id(), "");
    }

    #[test]
    fn touch_only_signature_change_dedupes_same_content() {
        let mut follow = TranscriptFollow::new();
        follow.follow("conv-1");
        follow.observe(FileSignature::from_meta(10, 1));
        assert!(follow.accept_content("same"));
        assert_eq!(
            follow.observe(FileSignature::from_meta(10, 2)),
            TranscriptPoll::Read { reset: false }
        );
        assert!(!follow.accept_content("same"));
        assert!(follow.accept_content("changed"));
    }
}
