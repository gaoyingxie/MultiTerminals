//! Named pipes, on Windows, with OVERLAPPED I/O.
//!
//! # Why this module exists at all
//!
//! This started as ~40 lines inside `main.rs` using synchronous handles: create
//! the instance, `ConnectNamedPipe`, then a thread per connection doing a blocking
//! `ReadFile` while a second thread did `WriteFile` on the same handle. It worked
//! for exactly one client. The second connection's read would succeed and its write
//! would fail with `ERROR_NO_DATA` — "the pipe is being closed" — while the client
//! sat there with the socket open the whole time.
//!
//! Measured, 2026-09-23: three simultaneous clients got zero replies; writing the
//! reply from the READ thread instead of the writer thread delivered all three. So
//! the defect was concurrent blocking I/O on one synchronous handle, not the
//! framing, not the accept loop, and not the client. (Node's daemon, which is
//! libuv and therefore overlapped throughout, answered all three on the same
//! machine.)
//!
//! That also explains the note in `docs/tauri-migration-phase1.md` about
//! `File::try_clone` producing writes that "only sometimes arrive": a duplicated
//! handle is a second handle to the SAME file object, so it did not and could not
//! have fixed this. What the daemon needed was for its I/O to stop serialising on
//! the handle at all.
//!
//! # What overlapped means here
//!
//! Every instance is created with `FILE_FLAG_OVERLAPPED`, which makes a blocking
//! `ReadFile`/`WriteFile` with a NULL `OVERLAPPED` illegal — so every call goes
//! through `PipeIo`, which passes a zeroed `OVERLAPPED` with its own event, waits
//! for that event, and collects the result with `GetOverlappedResult` before
//! returning.
//!
//! Deliberately NOT IOCP: the daemon already has a thread per connection, each
//! thread issues one operation at a time, and waiting on a per-direction event
//! keeps that shape. A completion port would mean rewriting the connection model to
//! serve the I/O model instead of the other way round.
//!
//! The `OVERLAPPED` lives on the stack of the call that issued it and the call does
//! not return until the operation has completed, so there is nothing to keep alive
//! and nothing to cancel on a timeout — this module has no timeouts, exactly like
//! the blocking calls it replaces.

use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};
use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};

/// Buffer sizes. Generous, because the whole point of this pipe is terminal output
/// moving in bursts; the daemon's own flow control, not this, is what bounds the
/// queue.
const PIPE_BUF: u32 = 512 * 1024;

/// The pipe path, in the one spelling both ends must agree on.
///
/// Node's `net` server on `\\.\pipe\<name>` creates a pipe object with exactly this
/// name, so writing it out by hand is what makes the two daemons interchangeable
/// rather than merely similar.
pub fn full_name(name: &str) -> String {
    format!(r"\\.\pipe\{name}")
}

fn wide(path: &str) -> Vec<u16> {
    path.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A manual-reset-free event: **auto-reset**, which is what an `OVERLAPPED`'s
/// `hEvent` must be when one operation at a time is waiting on it.
fn new_event() -> io::Result<HANDLE> {
    let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(handle)
}

/// Create a listening pipe instance, overlapped. Does NOT wait for anyone.
///
/// Split from `wait_for_client` because of an ordering that is easy to get
/// backwards and deadlocks when you do: the client waits for the discovery file, and
/// the discovery file has to be written once the pipe EXISTS. Doing it after the
/// first client connects means the client is waiting to connect before it will read
/// the file that would tell it it may connect.
///
/// `first` sets `FILE_FLAG_FIRST_PIPE_INSTANCE`, which is how "another daemon
/// already owns this name" is detected: without it, `CreateNamedPipeW` happily
/// creates a SECOND pipe with the same name and a client's connection lands on
/// whichever one wins.
pub fn create_instance(path: &str, first: bool) -> io::Result<File> {
    let name = wide(path);
    let open_mode = PIPE_ACCESS_DUPLEX
        | FILE_FLAG_OVERLAPPED
        | if first {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            0
        };

    let handle = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            PIPE_UNLIMITED_INSTANCES,
            PIPE_BUF,
            PIPE_BUF,
            0,
            std::ptr::null(),
        )
    };

    if handle == INVALID_HANDLE_VALUE {
        let err = unsafe { GetLastError() };
        return Err(io::Error::from_raw_os_error(err as i32));
    }

    // The File takes ownership of the handle and closes it on drop.
    Ok(unsafe { File::from_raw_handle(handle) })
}

/// Block until a client connects to this instance.
pub fn wait_for_client(stream: &File) -> io::Result<()> {
    let handle = stream.as_raw_handle() as HANDLE;
    let event = new_event()?;
    let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
    ov.hEvent = event;

    let result = connect(handle, &mut ov, event);
    // The event's lifetime ends here: by the time this returns, either the
    // connection is complete or the operation was never started.
    unsafe { CloseHandle(event) };
    result
}

fn connect(handle: HANDLE, ov: &mut OVERLAPPED, event: HANDLE) -> io::Result<()> {
    let ok = unsafe { ConnectNamedPipe(handle, ov) };
    if ok != 0 {
        return Ok(());
    }
    match unsafe { GetLastError() } {
        // The client got there between CreateNamedPipe and ConnectNamedPipe. That is
        // a success, not a failure.
        ERROR_PIPE_CONNECTED => Ok(()),
        ERROR_IO_PENDING => {
            // Overlapped ConnectNamedPipe is asynchronous even for a client that is
            // already waiting, so a pending result is the ordinary path.
            if unsafe { WaitForSingleObject(event, INFINITE) } != WAIT_OBJECT_0 {
                return Err(io::Error::last_os_error());
            }
            let mut transferred = 0u32;
            if unsafe { GetOverlappedResult(handle, ov, &mut transferred, 0) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        err => Err(io::Error::from_raw_os_error(err as i32)),
    }
}

pub fn is_addr_in_use(e: &io::Error) -> bool {
    e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32)
}

/// One connected pipe, with an event per direction.
///
/// Owns the `File`, so an `Arc<PipeIo>` shared by a connection's reader and writer
/// threads keeps the handle open for as long as either of them is alive.
///
/// **`Send`/`Sync` are asserted, and here is the argument.** A `HANDLE` is a raw
/// pointer and carries no thread-safety proof. What makes this sound is that the two
/// events are used by exactly one thread each — `read` only by the reader,
/// `write_all` only by the writer — and that overlapped operations on one handle are
/// explicitly designed to be outstanding simultaneously. `OVERLAPPED` is the only
/// shared state and it is per-call and on the caller's stack. This is precisely the
/// property the synchronous version did NOT have, and the reason it needed a module
/// of its own.
pub struct PipeIo {
    file: File,
    read_event: HANDLE,
    write_event: HANDLE,
}

unsafe impl Send for PipeIo {}
unsafe impl Sync for PipeIo {}

impl PipeIo {
    pub fn new(file: File) -> io::Result<Self> {
        let read_event = new_event()?;
        let write_event = match new_event() {
            Ok(event) => event,
            Err(error) => {
                unsafe { CloseHandle(read_event) };
                return Err(error);
            }
        };
        Ok(PipeIo {
            read_event,
            write_event,
            file,
        })
    }

    fn handle(&self) -> HANDLE {
        self.file.as_raw_handle() as HANDLE
    }

    /// Read into `buf`, blocking until at least one byte arrives. `Ok(0)` is EOF.
    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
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
            return Ok(got as usize);
        }
        let err = unsafe { GetLastError() };
        if err != ERROR_IO_PENDING {
            return Err(io::Error::from_raw_os_error(err as i32));
        }
        if unsafe { WaitForSingleObject(self.read_event, INFINITE) } != WAIT_OBJECT_0 {
            return Err(io::Error::last_os_error());
        }
        if unsafe { GetOverlappedResult(self.handle(), &ov, &mut got, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(got as usize)
    }

    /// Write all of `data`. A pipe write may complete short, so this loops.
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
}

impl Drop for PipeIo {
    fn drop(&mut self) {
        // The File's own Drop closes the pipe handle; these two are ours.
        unsafe {
            CloseHandle(self.read_event);
            CloseHandle(self.write_event);
        }
    }
}
