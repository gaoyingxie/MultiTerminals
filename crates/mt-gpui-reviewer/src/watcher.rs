//! Disk reader and write-stability debounced reload helpers for `.pptx` files.

use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use mt_plugin_pptx_reviewer::{validate_document_bytes, validate_document_path};

/// Metadata fingerprint used by the 500 ms stat poller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    pub len: u64,
    pub modified: Option<SystemTime>,
}

/// Read the current `(len, modified)` stamp of `path` without reading file contents.
pub fn stat_file(path: &Path) -> Result<FileStamp, String> {
    let meta = std::fs::metadata(path)
        .map_err(|err| format!("Could not access presentation file: {err}"))?;
    if !meta.is_file() {
        return Err("Presentation path is no longer a regular file.".to_string());
    }
    Ok(FileStamp {
        len: meta.len(),
        modified: meta.modified().ok(),
    })
}

/// Read and validate a presentation file from disk (extension, ≤ 64 MiB, ZIP magic).
pub fn read_validated_document(path: &Path) -> Result<(Arc<[u8]>, FileStamp), String> {
    let _len = validate_document_path(path)?;
    let stamp = stat_file(path)?;
    let raw = std::fs::read(path)
        .map_err(|err| format!("Could not read presentation file: {err}"))?;
    validate_document_bytes(&raw)?;
    Ok((Arc::from(raw.into_boxed_slice()), stamp))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    #[test]
    fn validates_good_zip_file_and_rejects_bad_bytes() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("mt-reviewer-watch-{stamp}"));
        let _ = std::fs::create_dir_all(&dir);

        let good = dir.join("ok.pptx");
        std::fs::write(&good, b"PK\x03\x04fake-zip-content").expect("write");
        let (bytes, meta) = read_validated_document(&good).expect("read good");
        assert_eq!(bytes.as_ref(), b"PK\x03\x04fake-zip-content");
        assert_eq!(meta.len, 20);

        let bad = dir.join("bad.pptx");
        std::fs::write(&bad, b"not-a-zip").expect("write");
        assert!(read_validated_document(&bad).is_err());

        let wrong_ext = dir.join("old.ppt");
        std::fs::write(&wrong_ext, b"PK\x03\x04fake").expect("write");
        assert!(read_validated_document(&wrong_ext).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
