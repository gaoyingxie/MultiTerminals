//! A Win32 job object per terminal, so killing one takes its whole tree down.
//!
//! On Windows a ConPTY child outlives the pty: closing the pseudoconsole does not kill the
//! shell, and the shell's own children (builds, watchers, agents) hold the console and keep
//! running. The daemon has to take the tree down itself, and until now it did that with
//! `taskkill /pid <n> /T /F` — a spawned program, a 3-second timeout to bound it, and an
//! ordering hazard the Node daemon documented from measurement:
//!
//! ```text
//!     taskkill then kill  -> 0 leaked
//!     kill then taskkill  -> 1 leaked (the grandchild survives)
//! ```
//!
//! because killing the shell first reaps it before `taskkill` can walk its tree. A job
//! object removes all three problems at once: membership is a property of the PROCESS, not
//! a snapshot somebody has to take at the right moment, so anything the shell spawns is in
//! the job too. `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` then means "when this handle closes,
//! everything in the job dies" — there is no order left to get wrong, and no external
//! program to depend on.
//!
//! **The one thing that is not identical:** `taskkill /T` walks the tree at KILL time, so a
//! process started after the snapshot is still taken. A job takes children by inheritance,
//! which means a process has to be assigned before IT spawns anything. Assignment happens
//! immediately after `spawn_command` returns, and the window is the microseconds between
//! then and the shell drawing a prompt — a shell cannot spawn a child it has not started
//! parsing arguments for. Closing that window entirely needs `CREATE_SUSPENDED` at spawn,
//! which `portable-pty` does not offer.
//!
//! If the job cannot be made at all — an exhausted handle table, or a parent that put this
//! daemon in a job that forbids nesting, both of which have never been observed here — the
//! caller falls back to `taskkill`, and says so in the log.

#[cfg(windows)]
mod platform {
    use std::io;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
    };

    /// One job, one terminal.
    ///
    /// Holds the only handle to the job: dropping it is what kills what is left inside,
    /// which is the same thing [`Job::kill`] does explicitly. Both paths matter — a daemon
    /// shutting down should not need to walk its sessions.
    pub struct Job {
        handle: HANDLE,
    }

    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    impl Job {
        /// A job whose contents die with this handle.
        pub fn create() -> io::Result<Job> {
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }

            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = unsafe {
                SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const std::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 0 {
                let err = io::Error::last_os_error();
                unsafe { CloseHandle(handle) };
                return Err(err);
            }
            Ok(Job { handle })
        }

        /// Put `pid` in this job. Every process it spawns afterwards is in it too.
        pub fn assign(&self, pid: u32) -> io::Result<()> {
            let process = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid) };
            if process.is_null() {
                return Err(io::Error::last_os_error());
            }
            let ok = unsafe { AssignProcessToJobObject(self.handle, process) };
            let err = if ok == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            };
            unsafe { CloseHandle(process) };
            err
        }

        /// Kill everything in the job, and do not answer until the kernel says it is empty.
        ///
        /// **The wait is not politeness.** `TerminateJobObject` returns as soon as it has
        /// asked; the processes die asynchronously, and a shell dies before the child it
        /// spawned does. So a caller that kills a terminal and then looks at the process
        /// list would be racing the kernel — which is exactly what `test:daemon`'s "and
        /// takes the running child with it" caught: with `taskkill` that check passed
        /// because the old path waited for `taskkill` to exit, and a job that returns
        /// immediately made it a coin toss.
        ///
        /// The bound is the same 3 seconds the `taskkill` path used: a teardown that has
        /// not finished by then is not going to.
        pub fn kill(&self) {
            unsafe { TerminateJobObject(self.handle, 1) };
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while std::time::Instant::now() < deadline {
                match self.active_processes() {
                    Some(0) => return,
                    // A job whose count cannot be read is not worth waiting on: the
                    // termination is already under way.
                    None => return,
                    Some(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
                }
            }
        }

        /// How many processes are still in the job, or `None` if the query failed.
        ///
        /// Public because the kill path logs it: a job that reports zero BEFORE the kill is
        /// a job the terminal was never actually in, which is a leak that would otherwise
        /// look like a terminal dying by itself.
        pub fn count(&self) -> Option<u32> {
            self.active_processes()
        }

        /// How many processes are still in the job, or `None` if the query failed.
        fn active_processes(&self) -> Option<u32> {
            use windows_sys::Win32::System::JobObjects::{
                JobObjectBasicAccountingInformation, QueryInformationJobObject,
                JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
            };

            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
            let ok = unsafe {
                QueryInformationJobObject(
                    self.handle,
                    JobObjectBasicAccountingInformation,
                    &mut info as *mut _ as *mut std::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    std::ptr::null_mut(),
                )
            };
            (ok != 0).then_some(info.ActiveProcesses)
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // `KILL_ON_JOB_CLOSE` makes this a kill as well as a release, which is what
            // keeps a terminal's tree from outliving the terminal.
            unsafe { CloseHandle(self.handle) };
        }
    }
}

pub use platform::Job;

/// A job for `pid`, or the reason there is none.
///
/// An error is returned rather than logged because this module has no logger — the daemon's
/// is an `Arc<Logger>` the caller holds — and because the caller is the one that must decide
/// what to do instead.
pub fn join(pid: u32) -> Result<Job, String> {
    let job = Job::create().map_err(|e| format!("job object could not be created: {e}"))?;
    if pid == 0 {
        // `process_id()` answered nothing, so there is nothing to put in the job. The job
        // itself is still worth keeping: an empty job that dies with the session is
        // harmless, and whoever gets here has no better option.
        return Ok(job);
    }
    job.assign(pid)
        .map_err(|e| format!("process {pid} could not be put in a job object: {e}"))?;
    Ok(job)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(windows)]
    fn a_job_can_be_made_and_killing_it_ends_what_is_inside() {
        // A child of this test, put in a job, killed through the job. NOT this process:
        // `KILL_ON_JOB_CLOSE` means closing the handle kills the contents, so a test that
        // put ITSELF in a job would kill the test runner the moment the guard dropped —
        // which is what the first version of this test did.
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let mut child = Command::new("cmd")
            // ~30 seconds if nothing kills it, which is what makes the assertion below
            // mean something.
            .args(["/c", "ping -n 30 127.0.0.1"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("a child to put in the job");

        let job = join(child.id()).expect("the child is assignable to a job");
        job.kill();
        let status = child.wait().expect("the child can be waited for");
        assert!(!status.success(), "the job killed it: {status:?}");
    }

    #[test]
    #[cfg(windows)]
    fn joining_reports_failure_rather_than_pretending() {
        // A pid that cannot exist: the assignment fails, and the answer is an error so the
        // caller can fall back instead of assuming the tree will die.
        assert!(join(u32::MAX).is_err());
    }
}
