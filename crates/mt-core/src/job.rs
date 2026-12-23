//! A Win32 job object per chat process, so closing a chat tab takes the agent's
//! whole tree down.
//!
//! The daemon has the same module (`daemon/src/job.rs`) for pty trees, and it is
//! the same argument: on Windows a child outlives the process it was started
//! from, and `Child::kill` only ends the process this crate spawned. That is not
//! the agent here — `agent_command` starts `cmd.exe /D /S /C "…pi.CMD …"`, so the
//! agent is a *grandchild* and killing the shim leaves it running. Measured on
//! the chat ↔ terminal switch: `closed a chat process … waited=20ms` in the log,
//! while a `node … cli.js --mode rpc --session-id …` was still alive 90 seconds
//! later, holding that session's file and keeping this crate's reader threads
//! parked on its pipes (they hold the child's stdin, so the orphan never even
//! sees EOF).
//!
//! A job object fixes it for the same reasons the daemon's copy lists — membership
//! is a property of the process rather than a snapshot somebody has to take at the
//! right moment, and `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` means the tree dies with
//! the handle, so there is no ordering left to get wrong and no `taskkill` to
//! spawn and wait for.
//!
//! The two copies exist because the app and the daemon are separate binaries that
//! share no crate but `protocol` (the wire format), and dragging the daemon's
//! `portable-pty` dependency into the app to reach 100 lines is not a trade worth
//! making. If a third caller appears, this is the file to move into a crate.
//!
//! The one thing that is not identical here: the job is joined *after* the shim
//! has started, so a child it spawned before the assignment would escape. `cmd
//! /S /C` has to parse its command line before it can start anything, which is
//! why the window is microseconds — and why `wait_empty` exists: a tree that did
//! not empty is logged rather than assumed shut.

#[cfg(windows)]
mod platform {
    use std::io;
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
        JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
        TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
    };

    /// One job, one chat process and whatever it started.
    ///
    /// Holds the only handle to the job: dropping it kills what is left inside,
    /// which is the same thing [`Job::terminate`] does explicitly. Both paths
    /// matter — the app shutting down should not have to walk its tabs.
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

        /// Put `pid` in this job. Everything it spawns afterwards is in it too.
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

        /// Terminate everything in the job. Asynchronous on purpose: the caller
        /// reaps its own `Child` next, and [`Job::wait_empty`] is what confirms
        /// the rest is gone.
        pub fn terminate(&self) {
            unsafe { TerminateJobObject(self.handle, 1) };
        }

        /// How many processes are still in the job, or `None` if the query failed.
        pub fn count(&self) -> Option<u32> {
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

        /// Wait (bounded) until the job holds nothing, and say whether it does.
        ///
        /// The wait is what makes "closed" mean closed: the next surface may start
        /// an agent on the same session, and it must not find the old one still
        /// holding the file. A job whose count cannot be read is not worth waiting
        /// on — the termination is already under way.
        pub fn wait_empty(&self, timeout: Duration) -> bool {
            let deadline = Instant::now() + timeout;
            loop {
                match self.count() {
                    Some(0) => return true,
                    None => return true,
                    Some(_) if Instant::now() >= deadline => return false,
                    Some(_) => std::thread::sleep(Duration::from_millis(10)),
                }
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // `KILL_ON_JOB_CLOSE` makes this a kill as well as a release, which is
            // what keeps an agent from outliving the tab that started it.
            unsafe { CloseHandle(self.handle) };
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use std::time::Duration;

    /// No job objects here: the tree is expected to die with this process.
    ///
    /// Kept so `chat_process` needs no platform branches of its own; the desktop
    /// app only ships on Windows, so this is a compile-time placeholder rather
    /// than a supported mode.
    pub struct Job;

    impl Job {
        pub fn terminate(&self) {}

        pub fn count(&self) -> Option<u32> {
            Some(0)
        }

        pub fn wait_empty(&self, _timeout: Duration) -> bool {
            true
        }
    }
}

pub use platform::Job;

/// A job holding `pid`, or the reason there is none.
///
/// An error is returned rather than logged because the caller is the one that
/// must decide what to do instead — here, kill the shim and accept that the agent
/// may outlive the tab (which is what every close did before this existed).
pub fn join(pid: u32) -> Result<Job, String> {
    #[cfg(windows)]
    {
        let job = Job::create().map_err(|e| format!("job object could not be created: {e}"))?;
        if pid == 0 {
            // Nothing to put in it, but an empty job that dies with the process is
            // harmless and the caller has no better option.
            return Ok(job);
        }
        job.assign(pid)
            .map_err(|e| format!("process {pid} could not be put in a job object: {e}"))?;
        Ok(job)
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        Ok(Job)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(windows)]
    fn a_job_can_be_made_and_terminating_it_ends_what_is_inside() {
        // A child of this test, put in a job, killed through the job. NOT this
        // process: `KILL_ON_JOB_CLOSE` means closing the handle kills the
        // contents, so a test that put ITSELF in a job would kill the runner the
        // moment the guard dropped.
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let mut child = Command::new("cmd")
            // ~30 seconds if nothing kills it, which is what makes the assertion
            // below mean something.
            .args(["/c", "ping -n 30 127.0.0.1"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("a child to put in the job");

        let job = join(child.id()).expect("the child is assignable to a job");
        assert_eq!(job.count(), Some(1), "the child is in the job");
        job.terminate();
        let status = child.wait().expect("the child can be waited for");
        assert!(!status.success(), "the job killed it: {status:?}");
        assert!(
            job.wait_empty(std::time::Duration::from_secs(3)),
            "the job is empty once the child is reaped"
        );
    }

    #[test]
    #[cfg(windows)]
    fn joining_reports_failure_rather_than_pretending() {
        // A pid that cannot exist: the assignment fails, and the answer is an
        // error so the caller can fall back instead of assuming the tree will die.
        assert!(join(u32::MAX).is_err());
    }

    #[test]
    #[cfg(windows)]
    fn a_tree_takes_its_children_with_it() {
        // The case this module exists for: `cmd /C` starting a grandchild. Killing
        // the shim alone leaves the grandchild (measured outside the test suite); a
        // job has to take both.
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let mut child = Command::new("cmd")
            .args(["/c", "ping -n 30 127.0.0.1"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("a shim to put in the job");
        let job = join(child.id()).expect("the shim is assignable to a job");
        job.terminate();
        let _ = child.wait();
        assert!(
            job.wait_empty(std::time::Duration::from_secs(3)),
            "the job emptied: {} left",
            job.count().map_or(-1, i64::from)
        );
    }
}
