//! Windows Job Object containment for the owned dedicated server.
//!
//! The child is created suspended, assigned to a fresh job, and only then
//! resumed, so every descendant it starts is inside the job from its first
//! instruction. Stopping a faulted or hung child terminates the whole job.
//!
//! **Supervisor-death policy.** The job is created *without*
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. If the supervisor dies, Keen keeps
//! running and the instance reservation stays held, which matches the owner's
//! "reservation retained" crash semantics: an unsupervised world keeps its
//! players and unsaved progress instead of being killed without a save. A
//! restarted supervisor adopts the live child by its recorded identity (PID,
//! creation time and image path).
//!
//! **Named job for adoption.** A job's name disappears when its last handle
//! closes, even while processes remain inside it, so a dead supervisor's job
//! could not be reopened. The supervisor therefore names the job
//! (`Local\Heimdall-<node>-<run>`) and lets the child inherit one duplicate
//! handle with `JOB_OBJECT_QUERY` access only. That handle keeps the name
//! alive exactly as long as the child lives, and a successor supervisor
//! reopens the job by name and confirms membership with `IsProcessInJob`
//! before it trusts it. Without a name (or if reopening fails) an adopted
//! process is controlled through its own handle.
//!
//! The job sets `JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION`, so a crashing
//! server exits instead of waiting on a Windows Error Reporting dialog that
//! would otherwise look like a hang.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle, RawHandle};
use std::process::{Child, Command};
use std::ptr;
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    DuplicateHandle, HANDLE, STILL_ACTIVE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob,
    JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, OpenJobObjectW, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, GetCurrentProcess, GetExitCodeProcess, OpenProcess, OpenThread,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION, PROCESS_SET_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, ResumeThread, THREAD_SUSPEND_RESUME, TerminateProcess,
    WaitForSingleObject,
};

/// Exit code used when Heimdall terminates a child or job.
pub const TERMINATED: u32 = 0xC0DE_0001;
const JOB_OBJECT_QUERY: u32 = 0x0004;
const JOB_OBJECT_TERMINATE: u32 = 0x0008;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// A process Heimdall owns: either spawned into a job or adopted after a
/// supervisor restart.
pub struct OwnedProcess {
    pid: u32,
    process: OwnedHandle,
    job: Option<OwnedHandle>,
}

impl OwnedProcess {
    /// Spawn `command` suspended, place it in a new job, then resume it.
    /// On any failure after creation the child is terminated before returning.
    /// With `job_name`, the job is named and the child inherits a
    /// query-only handle to it (see the module docs).
    pub fn spawn(command: &mut Command, job_name: Option<&str>) -> io::Result<Self> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
        let job = new_job(job_name)?;
        let keepalive = match job_name {
            Some(_) => Some(inheritable_query_handle(&job)?),
            None => None,
        };
        let spawned = command.spawn();
        // The child holds its own inherited copy now; ours is not needed.
        drop(keepalive);
        let child: Child = spawned?;
        let pid = child.id();
        // SAFETY: Child owns a valid process handle; we take ownership of it.
        let process = unsafe { OwnedHandle::from_raw_handle(child.into_raw_handle()) };
        let terminate = |process: &OwnedHandle| {
            // SAFETY: the handle is a live process handle with terminate rights.
            unsafe { TerminateProcess(process.as_raw_handle(), TERMINATED) };
        };
        // SAFETY: both handles are live and owned.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) } == 0 {
            let error = io::Error::last_os_error();
            terminate(&process);
            return Err(error);
        }
        if let Err(error) = resume_threads(pid) {
            // SAFETY: job handle is live; kills the suspended child.
            unsafe { TerminateJobObject(job.as_raw_handle(), TERMINATED) };
            return Err(error);
        }
        Ok(Self {
            pid,
            process,
            job: Some(job),
        })
    }

    /// Open an existing process for supervision after a supervisor restart.
    /// With `job_name`, the named job is reopened and kept only if the
    /// process is verifiably inside it.
    pub fn adopt(pid: u32, job_name: Option<&str>) -> io::Result<Self> {
        // SAFETY: OpenProcess takes a numeric PID; the result is owned below.
        let raw = unsafe {
            OpenProcess(
                // SET rights: the CPU planner re-applies its placement and priority.
                PROCESS_QUERY_LIMITED_INFORMATION
                    | PROCESS_SYNCHRONIZE
                    | PROCESS_TERMINATE
                    | PROCESS_SET_INFORMATION
                    | PROCESS_SET_LIMITED_INFORMATION,
                0,
                pid,
            )
        };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut adopted = Self {
            pid,
            // SAFETY: raw is a fresh, owned process handle.
            process: unsafe { OwnedHandle::from_raw_handle(raw as RawHandle) },
            job: None,
        };
        if let Some(name) = job_name {
            let name = wide(name);
            // SAFETY: name is NUL-terminated; the result is owned below.
            let job = unsafe {
                OpenJobObjectW(JOB_OBJECT_QUERY | JOB_OBJECT_TERMINATE, 0, name.as_ptr())
            };
            if !job.is_null() {
                // SAFETY: fresh owned job handle.
                adopted.job = Some(unsafe { OwnedHandle::from_raw_handle(job as RawHandle) });
                if !adopted.in_job().unwrap_or(false) {
                    adopted.job = None;
                }
            }
        }
        Ok(adopted)
    }

    #[cfg(test)]
    pub fn has_job(&self) -> bool {
        self.job.is_some()
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn raw(&self) -> HANDLE {
        self.process.as_raw_handle()
    }

    /// True when the process is a member of the job Heimdall created.
    pub fn in_job(&self) -> io::Result<bool> {
        let Some(job) = &self.job else {
            return Ok(false);
        };
        let mut result = 0;
        // SAFETY: both handles are live; result points to a BOOL.
        if unsafe { IsProcessInJob(self.raw(), job.as_raw_handle(), &mut result) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(result != 0)
    }

    /// `Ok(Some(code))` once the process has exited.
    pub fn try_wait(&self) -> io::Result<Option<u32>> {
        self.wait_for(Duration::ZERO)
    }

    pub fn wait_for(&self, limit: Duration) -> io::Result<Option<u32>> {
        let millis = u32::try_from(limit.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: the handle is a live process handle with SYNCHRONIZE.
        match unsafe { WaitForSingleObject(self.raw(), millis) } {
            WAIT_OBJECT_0 => {
                let mut code = 0;
                // SAFETY: the handle is live; code points to a u32.
                if unsafe { GetExitCodeProcess(self.raw(), &mut code) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                debug_assert_ne!(code, STILL_ACTIVE as u32);
                Ok(Some(code))
            }
            WAIT_TIMEOUT => Ok(None),
            _ => Err(io::Error::last_os_error()),
        }
    }

    /// Terminate the job (the child and every descendant), or only the
    /// process when it was adopted without a job, then wait for exit.
    pub fn kill(&self) -> io::Result<u32> {
        // SAFETY: handles are live and owned.
        let ok = match &self.job {
            Some(job) => unsafe { TerminateJobObject(job.as_raw_handle(), TERMINATED) },
            None => unsafe { TerminateProcess(self.raw(), TERMINATED) },
        };
        if ok == 0 {
            let error = io::Error::last_os_error();
            if self.try_wait()?.is_none() {
                return Err(error);
            }
        }
        self.wait_for(Duration::from_secs(30))?
            .ok_or_else(|| io::Error::other("the terminated process did not exit within 30 s"))
    }
}

fn inheritable_query_handle(job: &OwnedHandle) -> io::Result<OwnedHandle> {
    let mut duplicate: HANDLE = ptr::null_mut();
    // SAFETY: duplicating our own live job handle within this process.
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            job.as_raw_handle(),
            GetCurrentProcess(),
            &mut duplicate,
            JOB_OBJECT_QUERY,
            1,
            0,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fresh owned duplicate.
    Ok(unsafe { OwnedHandle::from_raw_handle(duplicate as RawHandle) })
}

fn new_job(name: Option<&str>) -> io::Result<OwnedHandle> {
    const ERROR_ALREADY_EXISTS: i32 = 183;
    let name = name.map(wide);
    let name_ptr = name.as_ref().map_or(ptr::null(), |name| name.as_ptr());
    // SAFETY: null attributes; the name is null or NUL-terminated.
    let raw = unsafe { CreateJobObjectW(ptr::null(), name_ptr) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let existed = io::Error::last_os_error().raw_os_error() == Some(ERROR_ALREADY_EXISTS);
    // SAFETY: raw is a fresh, owned job handle.
    let job = unsafe { OwnedHandle::from_raw_handle(raw as RawHandle) };
    if name.is_some() && existed {
        return Err(io::Error::other("a job with this name already exists"));
    }
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    // Deliberately no KILL_ON_JOB_CLOSE: see the module documentation.
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
    // SAFETY: limits is a valid structure of the declared size.
    let ok = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

fn resume_threads(pid: u32) -> io::Result<()> {
    // SAFETY: a thread snapshot of the whole system; owned below.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot.is_null() || snapshot as isize == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: snapshot is a fresh owned handle.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot as RawHandle) };
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut resumed = 0;
    // SAFETY: entry is a properly sized THREADENTRY32.
    let mut more = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: OpenThread takes a numeric thread ID; owned below.
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if thread.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: fresh owned thread handle.
            let thread = unsafe { OwnedHandle::from_raw_handle(thread as RawHandle) };
            // SAFETY: the handle has THREAD_SUSPEND_RESUME access.
            if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
                return Err(io::Error::last_os_error());
            }
            resumed += 1;
        }
        // SAFETY: as above.
        more = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) } != 0;
    }
    if resumed == 0 {
        return Err(io::Error::other(
            "the suspended child has no thread to resume",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;

    fn sleeper() -> Command {
        let mut command = Command::new("powershell.exe");
        command
            .args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    #[test]
    fn spawns_into_a_job_and_terminates_the_whole_job() {
        let child = OwnedProcess::spawn(&mut sleeper(), None).unwrap();
        assert!(child.job.is_some());
        assert!(child.in_job().unwrap());
        assert_eq!(child.try_wait().unwrap(), None);
        assert_eq!(child.kill().unwrap(), TERMINATED);
        assert_eq!(child.try_wait().unwrap(), Some(TERMINATED));
    }

    #[test]
    fn adopts_a_running_process_by_pid() {
        let child = OwnedProcess::spawn(&mut sleeper(), None).unwrap();
        let adopted = OwnedProcess::adopt(child.pid(), None).unwrap();
        assert!(adopted.job.is_none());
        assert_eq!(adopted.try_wait().unwrap(), None);
        adopted.kill().unwrap();
        assert!(child.try_wait().unwrap().is_some());
    }

    #[test]
    fn a_named_job_outlives_its_creator_and_is_reopened_on_adoption() {
        let name = format!("Local\\Heimdall-test-{}", std::process::id());
        let child = OwnedProcess::spawn(&mut sleeper(), Some(&name)).unwrap();
        let pid = child.pid();
        // Simulate the supervisor dying: drop every job handle we hold.
        let process = OwnedProcess::adopt(pid, None).unwrap();
        drop(child);
        let adopted = OwnedProcess::adopt(pid, Some(&name)).unwrap();
        assert!(adopted.has_job(), "the named job was not reopened");
        assert!(adopted.in_job().unwrap());
        assert_eq!(adopted.kill().unwrap(), TERMINATED);
        assert!(process.try_wait().unwrap().is_some());
        // A process outside the named job never adopts it.
        let other = OwnedProcess::spawn(&mut sleeper(), None).unwrap();
        // The live name is never reused for a second job.
        assert!(OwnedProcess::spawn(&mut sleeper(), Some(&name)).is_err());
        let second = format!("{name}-second");
        let fresh = OwnedProcess::spawn(&mut sleeper(), Some(&second)).unwrap();
        let wrong = OwnedProcess::adopt(other.pid(), Some(&second)).unwrap();
        assert!(!wrong.has_job());
        other.kill().unwrap();
        fresh.kill().unwrap();
    }
}
