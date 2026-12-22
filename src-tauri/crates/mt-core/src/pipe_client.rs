//! A named-pipe **client** for the terminal daemon, overlapped.
//!
//! `daemon/src/pipe.rs` is the server half of this: `create_instance` +
//! `wait_for_client` + `PipeIo`. Only the last of those three is needed here, and it
//! is written out again rather than shared, on purpose:
//!
//!   - the daemon crate links `portable-pty` and is not something the app may link;
//!   - the protocol crate is the wire format and nothing else (see its header);
//!   - so sharing these ~90 lines would mean a third workspace member whose entire
//!     content is a Win32 wrapper. If a third user appears, that is the moment to
//!     make it one.
//!
//! **Overlapped is not a style choice here.** The daemon's own header records the
//! measured failure of doing a blocking `ReadFile` and a blocking `WriteFile` from
//! two threads on one synchronous handle: a second client's writes came back
//! `ERROR_NO_DATA` while its socket sat open. A CLIENT has exactly that shape — a
//! reader thread parked in `read` for the life of the connection while command
//! threads write — so its handle is opened with `FILE_FLAG_OVERLAPPED` and every
//! call goes through an `OVERLAPPED` carrying its own event.
//!
//! One thing the server half does NOT have to do: time out. The daemon's reads are
//! the connection's lifetime, while the handshake here (`hello` → `ready`) needs a
//! deadline, so `read_timeout` exists and is the only place a cancelled operation is
//! a normal outcome rather than a shutdown.

use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

/// An auto-reset event, which is what an `OVERLAPPED`'s `hEvent` must be when one
/// operation at a time waits on it.
fn new_event() -> io::Result<HANDLE> {
    let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(handle)
}

fn wide(path: &str) -> Vec<u16> {
    path.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Open the daemon's pipe by name, overlapped.
///
/// The name is the server's (`daemon/src/pipe.rs::full_name` produces it, and the
/// daemon writes it into `daemon.json`); nothing here re-derives it, so the one
/// spelling both ends must agree on stays in one place.
pub fn open(path: &str) -> io::Result<Pipe> {
    let name = wide(path);
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            // No sharing. The daemon's instances are created with
            // `PIPE_UNLIMITED_INSTANCES`, so a client never has to wait its turn for
            // an instance — the only reason to open a pipe exclusively is to keep a
            // second handle on OUR end from existing.
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            std::ptr::null_mut(),
        )
    };

    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }

    // The File takes ownership of the handle and closes it on drop.
    let file = unsafe { File::from_raw_handle(handle) };
    Pipe::from_file(file)
}

/// One connected pipe, with an event per direction.
///
/// `Send`/`Sync` are asserted rather than derived, and the argument is `PipeIo`'s: a
/// `HANDLE` is a raw pointer and carries no thread-safety proof by itself. What makes
/// this sound is that the two events are used by one thread each — the reader owns
/// `read`/`read_timeout`, writers serialise on the client's own write lock — and that
/// overlapped operations on one handle are explicitly designed to be outstanding at
/// the same time. `OVERLAPPED` is per-call and lives on the caller's stack, so
/// nothing here is shared mutable state. That property is exactly what the daemon's
/// synchronous first version lacked.
pub struct Pipe {
    file: File,
    read_event: HANDLE,
    write_event: HANDLE,
}

unsafe impl Send for Pipe {}
unsafe impl Sync for Pipe {}

impl Pipe {
    fn from_file(file: File) -> io::Result<Self> {
        let read_event = new_event()?;
        let write_event = match new_event() {
            Ok(event) => event,
            Err(error) => {
                unsafe { CloseHandle(read_event) };
                return Err(error);
            }
        };
        Ok(Pipe {
            read_event,
            write_event,
            file,
        })
    }

    fn handle(&self) -> HANDLE {
        self.file.as_raw_handle() as HANDLE
    }

    /// Read with a deadline. `Ok(None)` means it expired with nothing read.
    ///
    /// The only read this client uses: an open-ended one cannot be interrupted by a
    /// flag, only by data, a close, or a cancel — and a cancel that arrives between
    /// two reads wakes nothing. A bounded read is what lets the reader thread look at
    /// its own exit condition.
    ///
    /// The operation is CANCELLED rather than abandoned on the way out: an
    /// outstanding `ReadFile` keeps its `OVERLAPPED` and this handle's ability to
    /// start another read. `CancelIoEx` is what reaps it — after it, the event
    /// signals, `GetOverlappedResult` returns the abort, and the handle is clean for
    /// the next call.
    pub fn read_timeout(&self, buf: &mut [u8], budget: Duration) -> io::Result<Option<usize>> {
        let ms = budget.as_millis().min(u32::MAX as u128) as u32;
        self.read_inner(buf, ms)
    }

    fn read_inner(&self, buf: &mut [u8], timeout_ms: u32) -> io::Result<Option<usize>> {
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = self.read_event;
        let mut got = 0u32;

        let ok = unsafe {
            ReadFile(
                self.handle(),
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut got,
                &mut ov,
            )
        };
        if ok != 0 {
            return Ok(Some(got as usize));
        }
        let err = unsafe { GetLastError() };
        if err != ERROR_IO_PENDING {
            return Err(io::Error::from_raw_os_error(err as i32));
        }

        match unsafe { WaitForSingleObject(self.read_event, timeout_ms) } {
            WAIT_OBJECT_0 => {}
            WAIT_TIMEOUT => {
                // Reap the operation we just gave up on, so this handle is usable
                // again. Its completion is reported through the same event.
                unsafe { CancelIoEx(self.handle(), std::ptr::null()) };
                unsafe { WaitForSingleObject(self.read_event, INFINITE) };
                let mut aborted = 0u32;
                unsafe { GetOverlappedResult(self.handle(), &ov, &mut aborted, 0) };
                return Ok(None);
            }
            _ => return Err(io::Error::last_os_error()),
        }

        if unsafe { GetOverlappedResult(self.handle(), &ov, &mut got, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Some(got as usize))
    }

    /// Write all of `data`. A pipe write may complete short, so this loops.
    ///
    /// Callers serialise: `PtyClient` holds one write lock for the connection, because
    /// this uses `write_event` and two writers would wait on the same event for two
    /// different operations.
    pub fn write_all(&self, data: &[u8]) -> io::Result<()> {
        let mut written_total = 0usize;
        while written_total < data.len() {
            let chunk = &data[written_total..];
            let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
            ov.hEvent = self.write_event;
            let mut wrote = 0u32;

            let ok = unsafe {
                WriteFile(
                    self.handle(),
                    chunk.as_ptr(),
                    chunk.len() as u32,
                    &mut wrote,
                    &mut ov,
                )
            };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err != ERROR_IO_PENDING {
                    return Err(io::Error::from_raw_os_error(err as i32));
                }
                if unsafe { WaitForSingleObject(self.write_event, INFINITE) } != WAIT_OBJECT_0 {
                    return Err(io::Error::last_os_error());
                }
                if unsafe { GetOverlappedResult(self.handle(), &ov, &mut wrote, 0) } == 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            if wrote == 0 {
                // A zero-byte completion on a non-empty write is a closed peer; the
                // alternative is an infinite loop that reports nothing.
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "the pipe accepted zero bytes",
                ));
            }
            written_total += wrote as usize;
        }
        Ok(())
    }

    /// Abort whatever read is outstanding, so a reader thread parked in `read` wakes
    /// up and the connection tears down. Used only on the deliberate exit path.
    pub fn cancel(&self) {
        unsafe { CancelIoEx(self.handle(), std::ptr::null()) };
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        // The File's own Drop closes the pipe handle; these two are ours.
        unsafe {
            CloseHandle(self.read_event);
            CloseHandle(self.write_event);
        }
    }
}
