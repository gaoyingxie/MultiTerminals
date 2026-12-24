//! Named-mutex helpers keyed by the user-data directory, kept apart from the wire DTOs.

use std::fmt::Write as _;
use std::path::Path;

use sha2::{Digest, Sha256};

fn data_dir_hash(data_dir: &Path) -> String {
    let flattened = data_dir.to_string_lossy().to_lowercase().replace('\\', "/");
    let flattened = flattened.trim_end_matches('/');
    let digest = Sha256::digest(flattened.as_bytes());
    let mut out = String::with_capacity(16);
    for byte in &digest[..8] {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// `Local\mt-agent-host-boot-<sha16>` and `Local\mt-agent-host-live-<sha16>-v<protocol>`,
/// keyed by `data_dir` so tests and dev runs never collide; the live mutex is also
/// scoped to the protocol version so an older host cannot block a newer one.
pub fn mutex_names(data_dir: &Path) -> (String, String) {
    let hash = data_dir_hash(data_dir);
    (
        format!("Local\\mt-agent-host-boot-{hash}"),
        format!("Local\\mt-agent-host-live-{hash}-v{}", super::protocol::PROTOCOL_VERSION),
    )
}

pub fn acquire_boot_mutex(data_dir: &Path) -> Result<Option<NamedMutex>, String> {
    NamedMutex::try_acquire(&mutex_names(data_dir).0)
}

pub fn acquire_live_mutex(data_dir: &Path) -> Result<Option<NamedMutex>, String> {
    NamedMutex::try_acquire(&mutex_names(data_dir).1)
}

#[cfg(windows)]
mod platform {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE,
    };
    use windows_sys::Win32::System::Threading::CreateMutexW;

    pub struct NamedMutex {
        handle: HANDLE,
    }

    unsafe impl Send for NamedMutex {}
    unsafe impl Sync for NamedMutex {}

    impl Drop for NamedMutex {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    impl NamedMutex {
        /// `Ok(None)` means another live owner already holds this name.
        pub fn try_acquire(name: &str) -> Result<Option<Self>, String> {
            let handle = unsafe { CreateMutexW(std::ptr::null(), 0, wide(name).as_ptr()) };
            if handle.is_null() {
                return Err(format!(
                    "could not create named mutex {name}: {}",
                    std::io::Error::last_os_error()
                ));
            }
            if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                unsafe { CloseHandle(handle) };
                return Ok(None);
            }
            Ok(Some(Self { handle }))
        }
    }
}

#[cfg(not(windows))]
mod platform {
    pub struct NamedMutex;

    impl NamedMutex {
        pub fn try_acquire(_name: &str) -> Result<Option<Self>, String> {
            Ok(Some(Self))
        }
    }
}

pub use platform::NamedMutex;
