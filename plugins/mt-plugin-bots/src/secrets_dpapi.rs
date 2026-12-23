//! Per-bot secret storage backed by Windows DPAPI (`CryptProtectData` / `CryptUnprotectData`).
//!
//! Secrets (such as MCP HTTP headers or stdio environment variables) are stored outside
//! `<bot_home>/tools.json` under:
//!
//! ```text
//! <user_data>/bots/.secrets/<bot_id>/<cred_id>.bin
//! ```
//!
//! - **Windows**: encrypted via Win32 `crypt32.dll` (`CRYPTPROTECT_UI_FORBIDDEN`), bound to the
//!   current Windows user account with zero external services or daemon dependencies.
//! - **Non-Windows**: falls back to `0600` owner-only JSON files under `0700` directories.
//! - **No value echo**: callers listing configured credentials must use [`list_secret_keys`],
//!   which returns only key names and never exposes plaintext values.


use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use super::skills_mount::safe_remove_dir_all_no_follow;
use super::store::atomic_write;

pub const SECRETS_DIR_NAME: &str = ".secrets";
const MAX_SECRET_ID_LEN: usize = 128;

const RESERVED_WINDOWS_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Validate a `bot_id` or `cred_id` used as a single path component under `.secrets/`.
///
/// Rejects path traversal (`..`, `/`, `\`, `:`), leading/trailing dots (which Windows strips
/// silently), whitespace/control characters, non-ASCII characters, overly long identifiers,
/// and reserved Windows DOS device names (`CON`, `NUL`, `COM1`, ...).
pub fn validate_secret_id(id: &str, label: &str) -> Result<(), String> {
    if id.is_empty() {
        return Err(format!("{label} must not be empty"));
    }
    if id.len() > MAX_SECRET_ID_LEN {
        return Err(format!(
            "{label} exceeds maximum length of {MAX_SECRET_ID_LEN} characters"
        ));
    }
    if id.starts_with('.') || id.ends_with('.') || id.contains("..") {
        return Err(format!(
            "invalid {label} '{id}': leading/trailing dots and '..' are not allowed"
        ));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
    {
        return Err(format!(
            "invalid {label} '{id}': only ASCII letters, digits, '-', '_', and '.' are allowed"
        ));
    }
    let stem = id.split('.').next().unwrap_or(id).to_ascii_lowercase();
    if RESERVED_WINDOWS_NAMES.contains(&stem.as_str()) {
        return Err(format!(
            "invalid {label} '{id}': reserved Windows device name is not allowed"
        ));
    }
    Ok(())
}

/// Root directory holding all per-bot encrypted secret blobs: `<data_dir>/bots/.secrets`.
pub fn secrets_root(data_dir: &Path) -> PathBuf {
    data_dir.join("bots").join(SECRETS_DIR_NAME)
}

/// Per-bot secret directory: `<data_dir>/bots/.secrets/<bot_id>`.
pub fn bot_secrets_dir(data_dir: &Path, bot_id: &str) -> Result<PathBuf, String> {
    validate_secret_id(bot_id, "bot_id")?;
    Ok(secrets_root(data_dir).join(bot_id))
}

/// Exact secret blob path: `<data_dir>/bots/.secrets/<bot_id>/<cred_id>.bin`.
pub fn secret_file_path(data_dir: &Path, bot_id: &str, cred_id: &str) -> Result<PathBuf, String> {
    validate_secret_id(bot_id, "bot_id")?;
    validate_secret_id(cred_id, "cred_id")?;
    Ok(secrets_root(data_dir)
        .join(bot_id)
        .join(format!("{cred_id}.bin")))
}

/// Encrypt a key-value secret map and write it atomically to
/// `<data_dir>/bots/.secrets/<bot_id>/<cred_id>.bin`.
pub fn write_secret_map(
    data_dir: &Path,
    bot_id: &str,
    cred_id: &str,
    secrets: &BTreeMap<String, String>,
) -> Result<(), String> {
    let path = secret_file_path(data_dir, bot_id, cred_id)?;
    let mut plaintext = serde_json::to_vec(secrets)
        .map_err(|e| format!("failed to serialize secret map '{cred_id}': {e}"))?;
    let protected_res = protect_bytes(&plaintext);
    zeroize_bytes(&mut plaintext);
    let protected = protected_res?;

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "failed to create secret directory {}: {e}",
                parent.display()
            )
        })?;
        restrict_dir_permissions(parent)?;
    }

    atomic_write(&path, &protected)?;
    restrict_file_permissions(&path)?;
    Ok(())
}

/// Read and decrypt a secret map from `<data_dir>/bots/.secrets/<bot_id>/<cred_id>.bin`.
///
/// Returns `Ok(None)` when the credential file does not exist. Returns `Err` if the IDs are
/// invalid, DPAPI decryption fails, or the decrypted payload is not a valid JSON string map.
pub fn read_secret_map(
    data_dir: &Path,
    bot_id: &str,
    cred_id: &str,
) -> Result<Option<BTreeMap<String, String>>, String> {
    let path = secret_file_path(data_dir, bot_id, cred_id)?;
    let ciphertext = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(format!(
                "failed to read secret file {}: {err}",
                path.display()
            ));
        }
    };

    let mut plaintext = unprotect_bytes(&ciphertext)?;
    let parsed = serde_json::from_slice::<BTreeMap<String, String>>(&plaintext)
        .map_err(|e| format!("failed to parse decrypted secret map '{cred_id}': {e}"));
    zeroize_bytes(&mut plaintext);
    parsed.map(Some)
}

/// Return only the sorted key names stored in a credential blob — never the secret values.
///
/// Missing credential files return an empty list.
pub fn list_secret_keys(
    data_dir: &Path,
    bot_id: &str,
    cred_id: &str,
) -> Result<Vec<String>, String> {
    match read_secret_map(data_dir, bot_id, cred_id)? {
        Some(map) => Ok(map.into_keys().collect()),
        None => Ok(Vec::new()),
    }
}

#[cfg(test)]
/// List all valid credential IDs currently stored for `bot_id` (names only, never values).
pub fn list_bot_credential_ids(data_dir: &Path, bot_id: &str) -> Result<Vec<String>, String> {
    let dir = bot_secrets_dir(data_dir, bot_id)?;
    let entries = match fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(format!(
                "failed to list secret directory {}: {err}",
                dir.display()
            ));
        }
    };

    let mut ids = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if let Some(cred_id) = name_str.strip_suffix(".bin") {
            if validate_secret_id(cred_id, "cred_id").is_ok() {
                ids.push(cred_id.to_string());
            }
        }
    }
    ids.sort();
    Ok(ids)
}

/// Delete a single encrypted credential blob for `bot_id`.
///
/// Returns `Ok(true)` if the blob existed and was removed, `Ok(false)` if already absent.
pub fn delete_secret(data_dir: &Path, bot_id: &str, cred_id: &str) -> Result<bool, String> {
    let path = secret_file_path(data_dir, bot_id, cred_id)?;
    match fs::remove_file(&path) {
        Ok(()) => {
            // Best-effort remove the per-bot secret directory if it is now empty.
            if let Some(parent) = path.parent() {
                let _ = fs::remove_dir(parent);
            }
            Ok(true)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(format!(
            "failed to delete secret file {}: {err}",
            path.display()
        )),
    }
}

/// Delete the entire `<data_dir>/bots/.secrets/<bot_id>` directory when removing a bot.
///
/// Uses non-following deletion so a stray junction/symlink can never escape into outside data.
/// Returns `Ok(true)` if the directory existed and was removed, `Ok(false)` if absent.
pub fn delete_all_bot_secrets(data_dir: &Path, bot_id: &str) -> Result<bool, String> {
    let dir = bot_secrets_dir(data_dir, bot_id)?;
    match fs::symlink_metadata(&dir) {
        Ok(_) => {
            safe_remove_dir_all_no_follow(&dir)?;
            Ok(true)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(format!(
            "failed to inspect bot secrets directory {}: {err}",
            dir.display()
        )),
    }
}

/// Best-effort volatile scrub of temporary plaintext secret buffers before drop.
fn zeroize_bytes(buf: &mut [u8]) {
    for byte in buf.iter_mut() {
        // SAFETY: `byte` is a valid, aligned, writable reference for the duration of the loop.
        unsafe {
            std::ptr::write_volatile(byte, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

#[cfg(not(windows))]
fn restrict_dir_permissions(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|e| {
        format!(
            "failed to restrict secret directory permissions on {}: {e}",
            path.display()
        )
    })
}

#[cfg(windows)]
fn restrict_dir_permissions(_path: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(not(windows))]
fn restrict_file_permissions(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|e| {
        format!(
            "failed to restrict secret file permissions on {}: {e}",
            path.display()
        )
    })
}

#[cfg(windows)]
fn restrict_file_permissions(_path: &Path) -> Result<(), String> {
    Ok(())
}

// ------------------------------------------------------------------ Platform DPAPI

/// Encrypt raw bytes using Windows DPAPI (`CryptProtectData`, current-user scope, no UI).
/// On non-Windows platforms this is a passthrough paired with `0600` file permissions.
#[cfg(windows)]
pub fn protect_bytes(plaintext: &[u8]) -> Result<Vec<u8>, String> {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let len = u32::try_from(plaintext.len())
        .map_err(|_| "secret payload exceeds Win32 DPAPI size limit".to_string())?;

    // Windows requires a non-null pointer even when `cbData == 0`; an empty slice's `as_ptr()`
    // is a non-null dangling pointer that satisfies DPAPI when `cbData == 0`.
    let input = CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: plaintext.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };

    // NUL-terminated UTF-16 description stored in the DPAPI blob metadata.
    let desc: Vec<u16> = "MultiTerminals Bot Secret"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `input` points to `plaintext` for the duration of the call, `desc` is
    // NUL-terminated UTF-16, and `output` receives a Win32 LocalAlloc buffer freed below.
    let ok = unsafe {
        CryptProtectData(
            &input,
            desc.as_ptr(),
            null(),
            null_mut(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        let err = std::io::Error::last_os_error();
        return Err(format!("DPAPI CryptProtectData failed: {err}"));
    }

    struct LocalBufGuard {
        ptr: *mut u8,
    }
    impl Drop for LocalBufGuard {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                // SAFETY: `ptr` was allocated by `CryptProtectData` via `LocalAlloc`.
                unsafe {
                    LocalFree(self.ptr as *mut c_void);
                }
            }
        }
    }
    let _guard = LocalBufGuard { ptr: output.pbData };

    if output.pbData.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: `CryptProtectData` succeeded and initialized `output.cbData` bytes at `output.pbData`.
    let slice = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) };
    Ok(slice.to_vec())
}

/// Decrypt raw bytes previously encrypted by [`protect_bytes`].
#[cfg(windows)]
pub fn unprotect_bytes(ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    if ciphertext.is_empty() {
        return Err("DPAPI ciphertext is empty".to_string());
    }
    let len = u32::try_from(ciphertext.len())
        .map_err(|_| "DPAPI ciphertext exceeds Win32 size limit".to_string())?;

    let input = CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: ciphertext.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };

    // SAFETY: `input` points to `ciphertext` for the call duration; `ppszDataDescr` is null so
    // no extra description buffer is allocated; `output.pbData` is scrubbed and freed on drop.
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            null_mut(),
            null(),
            null_mut(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        let err = std::io::Error::last_os_error();
        return Err(format!("DPAPI CryptUnprotectData failed: {err}"));
    }

    struct ScrubbedLocalBufGuard {
        ptr: *mut u8,
        len: usize,
    }
    impl Drop for ScrubbedLocalBufGuard {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                // SAFETY: `ptr` owns `len` writable bytes allocated by `CryptUnprotectData`.
                unsafe {
                    let slice = std::slice::from_raw_parts_mut(self.ptr, self.len);
                    zeroize_bytes(slice);
                    LocalFree(self.ptr as *mut c_void);
                }
            }
        }
    }
    let _guard = ScrubbedLocalBufGuard {
        ptr: output.pbData,
        len: output.cbData as usize,
    };

    if output.pbData.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: `CryptUnprotectData` succeeded and populated `output.cbData` bytes.
    let slice = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) };
    Ok(slice.to_vec())
}

#[cfg(not(windows))]
pub fn protect_bytes(plaintext: &[u8]) -> Result<Vec<u8>, String> {
    Ok(plaintext.to_vec())
}

#[cfg(not(windows))]
pub fn unprotect_bytes(ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    Ok(ciphertext.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_data_dir(label: &str) -> PathBuf {
        let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mt-bots-dpapi-test-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
        if needle.is_empty() {
            return false;
        }
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn dpapi_roundtrip_and_ciphertext_hides_plaintext() {
        let data_dir = temp_data_dir("roundtrip");
        let mut secrets = BTreeMap::new();
        secrets.insert(
            "Authorization".to_string(),
            "Bearer sk-super-secret-token-987654321".to_string(),
        );
        secrets.insert(
            "POSTGRES_URL".to_string(),
            "postgres://admin:p@ss&word%20@127.0.0.1:5432/prod".to_string(),
        );
        secrets.insert("UNICODE_NOTE".to_string(), "密钥-αβγ-🔐".to_string());

        write_secret_map(&data_dir, "bot_alpha-01", "cred_01", &secrets).expect("write secret");

        let blob_path =
            secret_file_path(&data_dir, "bot_alpha-01", "cred_01").expect("resolve path");
        assert!(blob_path.is_file(), "encrypted secret blob should exist");

        let raw_bytes = fs::read(&blob_path).expect("read encrypted blob");
        assert!(!raw_bytes.is_empty());

        #[cfg(windows)]
        {
            assert!(
                !contains_subslice(&raw_bytes, b"sk-super-secret-token-987654321"),
                "DPAPI ciphertext must not contain plaintext token"
            );
            assert!(
                !contains_subslice(&raw_bytes, b"Authorization"),
                "DPAPI ciphertext must not contain plaintext key name"
            );
            assert!(
                !contains_subslice(&raw_bytes, b"POSTGRES_URL"),
                "DPAPI ciphertext must not contain plaintext env key"
            );
        }

        let loaded = read_secret_map(&data_dir, "bot_alpha-01", "cred_01")
            .expect("decrypt secret")
            .expect("secret should exist");
        assert_eq!(loaded, secrets);

        // Keys-only listing never exposes values and returns deterministic sorted order.
        let keys = list_secret_keys(&data_dir, "bot_alpha-01", "cred_01").expect("list keys");
        assert_eq!(
            keys,
            vec![
                "Authorization".to_string(),
                "POSTGRES_URL".to_string(),
                "UNICODE_NOTE".to_string()
            ]
        );
        for k in &keys {
            assert!(!k.contains("sk-super-secret"));
            assert!(!k.contains("p@ss"));
        }

        let _ = fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn dpapi_empty_map_and_missing_credential() {
        let data_dir = temp_data_dir("empty-missing");

        assert_eq!(
            read_secret_map(&data_dir, "bot_1", "missing").expect("read missing"),
            None
        );
        assert_eq!(
            list_secret_keys(&data_dir, "bot_1", "missing").expect("list missing"),
            Vec::<String>::new()
        );

        let empty = BTreeMap::new();
        write_secret_map(&data_dir, "bot_1", "cred_empty", &empty).expect("write empty");
        assert_eq!(
            read_secret_map(&data_dir, "bot_1", "cred_empty").expect("read empty"),
            Some(empty)
        );

        let _ = fs::remove_dir_all(&data_dir);
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_rejects_tampered_ciphertext() {
        let data_dir = temp_data_dir("tampered");
        let mut secrets = BTreeMap::new();
        secrets.insert("API_KEY".to_string(), "top-secret-value".to_string());
        write_secret_map(&data_dir, "bot_tamper", "cred_1", &secrets).expect("write secret");

        let blob_path = secret_file_path(&data_dir, "bot_tamper", "cred_1").expect("path");
        let mut bytes = fs::read(&blob_path).expect("read blob");
        let mid = bytes.len() / 2;
        bytes[mid] ^= 0xFF;
        fs::write(&blob_path, &bytes).expect("overwrite tampered blob");

        let err = read_secret_map(&data_dir, "bot_tamper", "cred_1")
            .expect_err("tampered DPAPI blob must fail decryption");
        assert!(
            err.contains("CryptUnprotectData"),
            "unexpected error: {err}"
        );

        let _ = fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn rejects_path_traversal_and_invalid_ids() {
        let data_dir = temp_data_dir("invalid-ids");
        let bad_ids = [
            "",
            ".",
            "..",
            "../escape",
            "..\\escape",
            "bot/sub",
            "bot\\sub",
            "C:evil",
            ".hidden",
            "trailing.",
            "a..b",
            "has space",
            "has\ttab",
            "has\0nul",
            "CON",
            "nul",
            "aux.bin",
            "COM1",
            "lpt9.dat",
            "中文id",
        ];

        let map = BTreeMap::new();
        for bad in bad_ids {
            assert!(
                validate_secret_id(bad, "bot_id").is_err(),
                "expected invalid bot_id to fail: {bad:?}"
            );
            assert!(write_secret_map(&data_dir, bad, "cred_1", &map).is_err());
            assert!(write_secret_map(&data_dir, "bot_ok", bad, &map).is_err());
            assert!(read_secret_map(&data_dir, bad, "cred_1").is_err());
            assert!(read_secret_map(&data_dir, "bot_ok", bad).is_err());
            assert!(delete_secret(&data_dir, bad, "cred_1").is_err());
            assert!(delete_all_bot_secrets(&data_dir, bad).is_err());
        }

        let too_long = "a".repeat(MAX_SECRET_ID_LEN + 1);
        assert!(validate_secret_id(&too_long, "cred_id").is_err());

        // Valid identifiers with dashes, underscores, and internal dots are accepted.
        for good in ["bot-1", "bot_abc", "cred.v1", "A0_9-z"] {
            assert!(
                validate_secret_id(good, "cred_id").is_ok(),
                "expected valid id to pass: {good:?}"
            );
        }

        let _ = fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn delete_secret_and_delete_all_bot_secrets_clean_up_properly() {
        let data_dir = temp_data_dir("delete-cleanup");
        let mut s1 = BTreeMap::new();
        s1.insert("TOKEN".to_string(), "secret-1".to_string());
        let mut s2 = BTreeMap::new();
        s2.insert("TOKEN".to_string(), "secret-2".to_string());

        write_secret_map(&data_dir, "bot_a", "cred_1", &s1).expect("write a/1");
        write_secret_map(&data_dir, "bot_a", "cred_2", &s2).expect("write a/2");
        write_secret_map(&data_dir, "bot_b", "cred_1", &s1).expect("write b/1");

        assert_eq!(
            list_bot_credential_ids(&data_dir, "bot_a").expect("list a"),
            vec!["cred_1".to_string(), "cred_2".to_string()]
        );

        assert!(delete_secret(&data_dir, "bot_a", "cred_1").expect("delete a/1"));
        assert!(!delete_secret(&data_dir, "bot_a", "cred_1").expect("delete a/1 again"));
        assert_eq!(
            read_secret_map(&data_dir, "bot_a", "cred_1").expect("read deleted"),
            None
        );
        assert!(read_secret_map(&data_dir, "bot_a", "cred_2")
            .expect("read remaining")
            .is_some());

        // Deleting all secrets for bot_a removes its folder without touching bot_b.
        assert!(delete_all_bot_secrets(&data_dir, "bot_a").expect("delete all a"));
        assert!(!delete_all_bot_secrets(&data_dir, "bot_a").expect("delete all a again"));
        assert!(!bot_secrets_dir(&data_dir, "bot_a")
            .expect("dir a")
            .exists());
        assert_eq!(
            read_secret_map(&data_dir, "bot_b", "cred_1")
                .expect("read bot_b")
                .expect("bot_b still intact"),
            s1
        );

        let _ = fs::remove_dir_all(&data_dir);
    }
}
