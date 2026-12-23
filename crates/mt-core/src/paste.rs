//! Parking a clipboard image as a PNG on disk — the parking half of the Electron
//! main process's paste path, ported at the Tauri cutover.
//!
//! A pty carries text and nothing else — there is no side channel with a MIME type on it,
//! and the terminal-to-program escape codes that do exist (kitty's OSC 5522, the
//! bracketed-paste MIME proposal) are implemented by almost no terminal. So an image
//! cannot be pasted *into* a terminal at all. What can cross is a path, and that is
//! enough: the agent CLIs read a pasted path whose extension is an image as an image
//! attachment.
//!
//! PNG rather than whatever the clipboard offered, because the extension is the only
//! thing the far end gets to judge by: the agent CLIs recognise `png|jpe?g|gif|webp` and
//! treat anything else as ordinary text. A `.png` file holding BMP bytes would be
//! rejected downstream, so a format this app cannot turn into a real PNG is refused here
//! rather than mislabelled — the encode below is what makes that promise keepable.
//!
//! # What differs from the TypeScript
//!
//! Electron handed over `ClipboardItem`s keyed by MIME type, so the encode step
//! (`nativeImage.createFromBuffer`) was only reached for a non-PNG blob. `arboard` hands
//! over pixels — RGBA8 and a size — with no source format at all, so this module always
//! encodes. That is strictly better for the promise above and costs one encode of a
//! screenshot-sized buffer.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Subdirectory of the OS temp dir that parked images go in. Same name as the
/// TypeScript's, so a machine that has run both builds has one directory, not two.
const DIR_NAME: &str = "MultiTerminals";

/// How long a parked image is kept.
///
/// The file only has to exist at the instant the path is pasted — the agent CLI reads it
/// there and then. A day is slack for a path being re-read later in the same session,
/// without letting the directory grow without bound.
const KEEP_MS: u64 = 24 * 60 * 60 * 1000;

/// `\x89PNG\r\n\x1a\n` — the only thing the far end cannot check for itself.
const PNG_MAGIC: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

/// Makes a name unique when two pastes land in the same millisecond.
static SEQ: AtomicU64 = AtomicU64::new(0);

pub fn paste_dir() -> PathBuf {
    std::env::temp_dir().join(DIR_NAME)
}

/// Exactly the names `park_png` writes, so the sweep can never touch anything else.
fn is_parked_name(name: &str) -> bool {
    let Some(rest) = name
        .strip_prefix("paste-")
        .and_then(|n| n.strip_suffix(".png"))
    else {
        return false;
    };
    let mut parts = rest.split('-');
    let (Some(millis), Some(seq), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !millis.is_empty()
        && !seq.is_empty()
        && millis.bytes().all(|b| b.is_ascii_digit())
        && seq.bytes().all(|b| b.is_ascii_digit())
}

/// RGBA8 pixels as PNG bytes, or `None` when the buffer does not match the size.
pub fn encode_png(width: usize, height: usize, rgba: &[u8]) -> Option<Vec<u8>> {
    let pixel_bytes = width.checked_mul(height)?.checked_mul(4)?;
    if width == 0 || height == 0 || rgba.len() != pixel_bytes {
        return None;
    }
    let image = image::RgbaImage::from_raw(
        u32::try_from(width).ok()?,
        u32::try_from(height).ok()?,
        rgba.to_vec(),
    )?;
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png).ok()?;
    let bytes = out.into_inner();
    is_png(&bytes).then_some(bytes)
}

pub fn is_png(bytes: &[u8]) -> bool {
    bytes.len() >= PNG_MAGIC.len() && bytes[..PNG_MAGIC.len()] == PNG_MAGIC
}

/// Write the bytes into `dir` and answer the path.
fn park_in(dir: &Path, png: &[u8]) -> Option<String> {
    std::fs::create_dir_all(dir).ok()?;
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = SEQ.fetch_add(1, Ordering::SeqCst);
    let file = dir.join(format!("paste-{millis}-{seq}.png"));
    std::fs::write(&file, png).ok()?;
    Some(file.to_string_lossy().into_owned())
}

/// Park clipboard image bytes as a PNG and answer its path.
///
/// A failure answers `None` rather than a path to nothing, which the renderer already
/// reads as "nothing to paste".
pub fn park_png(png: &[u8]) -> Option<String> {
    park_in(&paste_dir(), png)
}

/// Drop parked images older than `KEEP_MS`. Called once at startup.
///
/// Nothing deletes a parked image at the moment it is used, because nothing can know when
/// the agent CLI is done reading it — so the sweep happens on the next launch instead,
/// which is bounded work over a directory that is usually tiny.
pub fn prune() {
    sweep(&paste_dir());
}

fn sweep(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        // Only the names this module writes: the directory is the OS temp dir's, and a
        // sweep that removed whatever it found there would be an app that deletes other
        // programs' files.
        if !is_parked_name(&entry.file_name().to_string_lossy()) {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|meta| meta.modified()) else {
            continue;
        };
        let Ok(age) = std::time::SystemTime::now().duration_since(modified) else {
            continue;
        };
        if age.as_millis() as u64 > KEEP_MS {
            if let Err(e) = std::fs::remove_file(entry.path()) {
                crate::log::log(
                    "paste",
                    "could not remove a parked image",
                    Some(&e.to_string()),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mt-paste-test-{}-{name}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_small_image_becomes_real_png_bytes() {
        let rgba = [
            255u8, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 9, 9, 9, 255,
        ];
        let png = encode_png(2, 2, &rgba).unwrap();
        assert!(
            is_png(&png),
            "the far end judges by the magic, not the extension"
        );
    }

    #[test]
    fn a_buffer_that_does_not_match_its_size_is_refused() {
        assert!(encode_png(4, 4, &[0, 0, 0, 255]).is_none());
        assert!(encode_png(1, 1, &[0; 8]).is_none());
        assert!(encode_png(0, 0, &[]).is_none());
        assert!(encode_png(usize::MAX, 2, &[]).is_none());
        assert!(encode_png(u32::MAX as usize + 2, 1, &[0; 4]).is_none());
    }

    #[test]
    fn parking_writes_a_named_file_and_answers_its_path() {
        let dir = tmp_dir("park");
        let png = encode_png(1, 1, &[0, 0, 0, 255]).unwrap();
        let file = park_in(&dir, &png).unwrap();
        let name = Path::new(&file)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(is_parked_name(&name), "{name}");
        assert_eq!(std::fs::read(&file).unwrap(), png);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn two_pastes_in_the_same_millisecond_do_not_collide() {
        let dir = tmp_dir("same-ms");
        let png = encode_png(1, 1, &[0, 0, 0, 255]).unwrap();
        let first = park_in(&dir, &png).unwrap();
        let second = park_in(&dir, &png).unwrap();
        assert_ne!(first, second);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn only_the_names_this_module_writes_look_like_parked_images() {
        for good in ["paste-1700000000000-0.png", "paste-1-12.png"] {
            assert!(is_parked_name(good), "{good}");
        }
        for bad in [
            "paste-.png",
            "paste-1.png",
            "paste-a-b.png",
            "paste-1-2-3.png",
            "other-1-2.png",
            "paste-1-2.PNG",
            "paste-1-2.png.exe",
        ] {
            assert!(!is_parked_name(bad), "{bad}");
        }
    }

    #[test]
    fn the_sweep_removes_old_images_and_leaves_everything_else_alone() {
        let dir = tmp_dir("prune");
        let png = encode_png(1, 1, &[0, 0, 0, 255]).unwrap();
        let fresh = park_in(&dir, &png).unwrap();
        let stranger = dir.join("not-ours.txt");
        std::fs::write(&stranger, "keep me").unwrap();
        let stranger_parked_name = dir.join("paste-not-ours.txt");
        std::fs::write(&stranger_parked_name, "keep me too").unwrap();

        // A parked image from yesterday: its write time is what the rule reads, and
        // `File::set_modified` is how the test makes one without an extra crate.
        let old = dir.join("paste-1-1.png");
        std::fs::write(&old, &png).unwrap();
        let yesterday =
            std::time::SystemTime::now() - std::time::Duration::from_millis(KEEP_MS + 60_000);
        std::fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(yesterday)
            .unwrap();

        sweep(&dir);

        assert!(
            !old.exists(),
            "an image older than the keep window is removed"
        );
        assert!(Path::new(&fresh).exists(), "a fresh image is kept");
        assert!(
            stranger.exists(),
            "a name this module did not write is never touched"
        );
        assert!(stranger_parked_name.exists(), "nor is a near miss");
        std::fs::remove_dir_all(&dir).ok();
    }
}
