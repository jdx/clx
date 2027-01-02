//! Assign the suspended command to an unnamed job before it can start
//! workers. Normal exits leave background processes alone.
use std::{
    io,
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    process::{Child, Command},
};
use windows_sys::Win32::{
    Foundation::{INVALID_HANDLE_VALUE, STATUS_CONTROL_C_EXIT},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        },
        JobObjects::{AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject},
        Threading::{
            CREATE_SUSPENDED, GetProcessIdOfThread, OpenThread, ResumeThread,
            THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
        },
    },
};

pub(super) struct Job {
    handle: OwnedHandle,
    child: Child,
}

impl Job {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        // SAFETY: null arguments request a private unnamed job.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the valid job handle now has a single owner.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        let mut child = command.creation_flags(CREATE_SUSPENDED).spawn()?;
        // SAFETY: both handles remain owned until the call returns.
        let assigned =
            unsafe { AssignProcessToJobObject(handle.as_raw_handle(), child.as_raw_handle()) };
        let result = if assigned == 0 {
            Err(io::Error::last_os_error())
        } else {
            resume(&child)
        };
        if let Err(error) = result {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok(Self { handle, child })
    }

    pub fn poll(&mut self, interrupted: bool, force: bool) -> io::Result<Option<i32>> {
        let status = self.child.try_wait()?;
        // The shell may exit on the first interrupt while a worker ignores it.
        if force || (interrupted && status.is_some()) {
            // SAFETY: this job contains only the supervised process tree.
            if unsafe {
                TerminateJobObject(self.handle.as_raw_handle(), STATUS_CONTROL_C_EXIT as u32)
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            self.child.wait()?;
            return Ok(Some(status.map_or(STATUS_CONTROL_C_EXIT, super::exit)));
        }
        Ok(status.map(super::exit))
    }
}

// Stable Rust doesn't expose Child's primary thread handle. The suspended
// child has not entered user code. Verify ownership again after opening.
fn resume(child: &Child) -> io::Result<()> {
    // SAFETY: snapshot and thread handles are checked and owned locally.
    // Thread32First/Next write only the indicated size into entry.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let snapshot = OwnedHandle::from_raw_handle(snapshot);
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut found = Thread32First(snapshot.as_raw_handle(), &mut entry);
        while found != 0 {
            if entry.th32OwnerProcessID == child.id() {
                let thread = OpenThread(
                    THREAD_QUERY_LIMITED_INFORMATION | THREAD_SUSPEND_RESUME,
                    0,
                    entry.th32ThreadID,
                );
                if thread.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let thread = OwnedHandle::from_raw_handle(thread);
                if GetProcessIdOfThread(thread.as_raw_handle()) != child.id() {
                    return Err(io::Error::other("lost the new command's main thread"));
                }
                if ResumeThread(thread.as_raw_handle()) == u32::MAX {
                    return Err(io::Error::last_os_error());
                }
                return Ok(());
            }
            entry.dwSize = size_of::<THREADENTRY32>() as u32;
            found = Thread32Next(snapshot.as_raw_handle(), &mut entry);
        }
        Err(io::Error::other(
            "could not find the new command's main thread",
        ))
    }
}

#[test]
fn forced_cancellation_terminates_workers_too() {
    use std::time::{Duration, Instant};
    use windows_sys::Win32::System::JobObjects::{
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JobObjectBasicAccountingInformation,
        QueryInformationJobObject,
    };
    fn active(job: &Job) -> u32 {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: job is live and the buffer has the requested type and size.
        let ok = unsafe {
            QueryInformationJobObject(
                job.handle.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                std::ptr::from_mut(&mut info).cast(),
                size_of_val(&info) as u32,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(ok, 0);
        info.ActiveProcesses
    }
    let mut job = Job::spawn(
        Command::new("cmd.exe")
            .args(["/d", "/c", "ping.exe", "-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null()),
    )
    .unwrap();
    let start = Instant::now();
    while active(&job) < 2 && start.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let before = active(&job);
    assert_eq!(job.poll(true, true).unwrap(), Some(STATUS_CONTROL_C_EXIT));
    assert!(before >= 2);
    let start = Instant::now();
    while active(&job) > 0 && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(active(&job), 0);
}
