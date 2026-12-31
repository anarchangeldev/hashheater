//! Child processes that can't outlive HashHeater (for external workloads:
//! miners, Folding@home, BOINC).
//!
//! - **Windows**: the child starts suspended, joins a Job Object with
//!   `KILL_ON_JOB_CLOSE`, then resumes. When HashHeater exits *or crashes*,
//!   Windows closes the job handle and kills the child and everything it
//!   started.
//! - **Linux and macOS**: own process group, plus a tiny watcher process that holds
//!   the reading end of a pipe from HashHeater. However HashHeater ends, the
//!   kernel closes the pipe and the watcher kills the group.

use std::io;
use std::process::{Child, Command};

pub struct SupervisedChild {
    child: Child,
    /// It has been waited for: its number may belong to another process now.
    reaped: bool,
    #[cfg(windows)]
    job: windows_job::Job,
    #[cfg(unix)]
    watcher: watcher::Watcher,
}

impl SupervisedChild {
    pub fn spawn(cmd: &mut Command) -> io::Result<Self> {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_SUSPENDED: u32 = 0x0000_0004;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let job = windows_job::Job::new()?;
            let mut child = cmd.creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW).spawn()?;
            if let Err(e) = job.assign(&child).and_then(|_| windows_job::resume(child.id())) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
            Ok(Self { child, reaped: false, job })
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
            // The watcher first: without one, nothing is started.
            let mut watcher = watcher::Watcher::start()?;
            let mut child = cmd.spawn()?;
            if let Err(e) = watcher.watch(child.id()) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
            Ok(Self { child, reaped: false, watcher })
        }
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// The child's piped stdout and stderr (once; `None` if not piped).
    pub fn take_output(&mut self) -> (Option<std::process::ChildStdout>, Option<std::process::ChildStderr>) {
        (self.child.stdout.take(), self.child.stderr.take())
    }

    /// `Some(status)` once it has exited.
    pub fn try_wait(&mut self) -> io::Result<Option<std::process::ExitStatus>> {
        let status = self.child.try_wait()?;
        if status.is_some() {
            self.reaped();
        }
        Ok(status)
    }

    /// Kill the child and everything it started, and reap it. Once it has
    /// been reaped, its number is never signalled again.
    pub fn kill(&mut self) {
        #[cfg(windows)]
        self.job.terminate(); // by handle: safe also after the child is gone
        if std::mem::replace(&mut self.reaped, true) {
            return;
        }
        // Group first, while the child keeps its number; then reap it.
        #[cfg(unix)]
        {
            kill_group(self.child.id());
            self.watcher.stop();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Just reaped: what it started is killed now, once, and its number
    /// is left alone from here on.
    fn reaped(&mut self) {
        let first = !std::mem::replace(&mut self.reaped, true);
        #[cfg(unix)]
        if first {
            kill_group(self.child.id());
            self.watcher.stop();
        }
        #[cfg(windows)]
        let _ = first; // the job handle needs no care
    }
}

#[cfg(unix)]
fn kill_group(group: u32) {
    #[cfg(test)]
    GROUP_SIGNALS.with(|n| n.set(n.get() + 1));
    unsafe {
        libc::kill(-(group as libc::pid_t), libc::SIGKILL);
    }
}

#[cfg(all(unix, test))]
thread_local! {
    static GROUP_SIGNALS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

impl Drop for SupervisedChild {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(unix)]
mod watcher {
    use std::io::{self, Write};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};

    /// Waits for the group's number, then for the end of the pipe. Without a
    /// number there is nothing to kill.
    const SCRIPT: &str = r#"read -r g && [ "$g" -gt 1 ] || exit 0; read -r _; kill -s KILL -- "-$g""#;

    pub struct Watcher(Child);

    impl Watcher {
        pub fn start() -> io::Result<Self> {
            Command::new("/bin/sh")
                .args(["-c", SCRIPT])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                // Its own group: Ctrl-C in a terminal must not take it first.
                .process_group(0)
                .spawn()
                .map(Self)
        }

        /// Kill the process group `group` once this process is gone.
        pub fn watch(&mut self, group: u32) -> io::Result<()> {
            let pipe = self.0.stdin.as_mut().ok_or_else(|| io::Error::other("the watcher has no pipe"))?;
            writeln!(pipe, "{group}")
        }

        #[cfg(test)]
        pub fn pid(&self) -> i32 {
            self.0.id() as i32
        }

        /// Stop watching. Killed, not told by closing the pipe: that means "kill the group".
        pub fn stop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    impl Drop for Watcher {
        fn drop(&mut self) {
            self.stop();
        }
    }
}

#[cfg(windows)]
mod windows_job {
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

    pub struct Job(HANDLE);
    // The handle is only used through &self / Drop.
    unsafe impl Send for Job {}

    impl Job {
        pub fn new() -> io::Result<Self> {
            unsafe {
                let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if h.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let job = Job(h);
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    h,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if ok == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(job)
            }
        }

        pub fn assign(&self, child: &std::process::Child) -> io::Result<()> {
            unsafe {
                if AssignProcessToJobObject(self.0, child.as_raw_handle() as HANDLE) == 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        }

        pub fn terminate(&self) {
            unsafe {
                TerminateJobObject(self.0, 1);
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // Closing the last handle kills every process in the job.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    /// Resume the threads of a process started with CREATE_SUSPENDED.
    pub fn resume(pid: u32) -> io::Result<()> {
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snap == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let mut entry: THREADENTRY32 = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
            let mut resumed = 0;
            let mut more = Thread32First(snap, &mut entry) != 0;
            while more {
                if entry.th32OwnerProcessID == pid {
                    let t = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                    if !t.is_null() {
                        if ResumeThread(t) != u32::MAX {
                            resumed += 1;
                        }
                        CloseHandle(t);
                    }
                }
                more = Thread32Next(snap, &mut entry) != 0;
            }
            CloseHandle(snap);
            if resumed == 0 {
                return Err(io::Error::other("could not resume the workload process"));
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn long_running() -> Command {
        #[cfg(windows)]
        {
            let mut c = Command::new("ping");
            c.args(["-n", "30", "127.0.0.1"]).stdout(std::process::Stdio::null());
            c
        }
        #[cfg(unix)]
        {
            let mut c = Command::new("sleep");
            c.arg("30");
            c
        }
    }

    #[test]
    fn child_runs_and_dies_on_drop() {
        let mut c = SupervisedChild::spawn(&mut long_running()).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert!(c.try_wait().unwrap().is_none(), "running (and resumed)");
        let t = Instant::now();
        drop(c);
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[cfg(unix)]
    fn wait_gone(pid: i32) -> bool {
        let t = Instant::now();
        while unsafe { libc::kill(pid, 0) } == 0 {
            if t.elapsed() > Duration::from_secs(5) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        true
    }

    /// The part of a HashHeater that crashes; started by the test below.
    #[cfg(unix)]
    #[test]
    #[ignore = "helper process of a_hard_kill_takes_the_child_along"]
    fn crashing_parent() {
        let Some(out) = std::env::var_os("HASHHEATER_TEST_PIDS") else { return };
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", r#"sleep 30 & echo "$$ $!" > "$0.tmp"; mv "$0.tmp" "$0"; wait"#]).arg(out);
        let _child = SupervisedChild::spawn(&mut cmd).unwrap();
        std::thread::sleep(Duration::from_secs(30));
    }

    #[cfg(unix)]
    #[test]
    fn a_hard_kill_takes_the_child_along() {
        let file = std::env::temp_dir().join(format!("hh-supervise-{}", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let mut parent = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "workload::supervise::tests::crashing_parent"])
            .env("HASHHEATER_TEST_PIDS", &file)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let t = Instant::now();
        let text = loop {
            if let Ok(s) = std::fs::read_to_string(&file) {
                break s;
            }
            assert!(t.elapsed() < Duration::from_secs(10), "the helper didn't start its child");
            std::thread::sleep(Duration::from_millis(50));
        };
        let _ = std::fs::remove_file(&file);
        let pids: Vec<i32> = text.split_whitespace().map(|p| p.parse().unwrap()).collect();
        assert_eq!(pids.len(), 2, "{text}");
        assert!(pids.iter().all(|&p| unsafe { libc::kill(p, 0) } == 0), "both run");
        // SIGKILL: no destructor, no exit handler.
        parent.kill().unwrap();
        parent.wait().unwrap();
        assert!(wait_gone(pids[0]), "the child outlived a hard kill");
        assert!(wait_gone(pids[1]), "what the child started outlived a hard kill");
    }

    #[cfg(unix)]
    #[test]
    fn a_finished_child_is_no_longer_watched() {
        let mut c = SupervisedChild::spawn(&mut Command::new("true")).unwrap();
        let t = Instant::now();
        while c.try_wait().unwrap().is_none() {
            assert!(t.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(20));
        }
        let watcher = c.watcher.pid();
        assert!(wait_gone(watcher), "the watcher stayed and could hit a reused number");
    }

    #[cfg(unix)]
    #[test]
    fn a_reaped_child_is_never_signalled_again() {
        let signals = || GROUP_SIGNALS.with(|n| n.get());
        let mut c = SupervisedChild::spawn(&mut Command::new("true")).unwrap();
        let t = Instant::now();
        while c.try_wait().unwrap().is_none() {
            assert!(t.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(20));
        }
        let after_reap = signals();

        c.kill();
        drop(c);

        assert_eq!(signals(), after_reap, "its number may be another process's by now");
    }

    #[cfg(unix)]
    #[test]
    fn a_killed_child_is_signalled_once_also_when_dropped() {
        let signals = || GROUP_SIGNALS.with(|n| n.get());
        let before = signals();
        let mut c = SupervisedChild::spawn(&mut long_running()).unwrap();

        c.kill();
        drop(c);

        assert_eq!(signals() - before, 1);
    }

    /// Closing the job handle (what Windows does when HashHeater crashes)
    /// kills the child on its own.
    #[cfg(windows)]
    #[test]
    fn closing_the_job_kills_the_child() {
        let c = std::mem::ManuallyDrop::new(SupervisedChild::spawn(&mut long_running()).unwrap());
        // Take the parts out without running SupervisedChild's own Drop.
        let (mut child, job) = unsafe { (std::ptr::read(&c.child), std::ptr::read(&c.job)) };
        drop(job);
        let t = Instant::now();
        while child.try_wait().unwrap().is_none() {
            assert!(t.elapsed() < Duration::from_secs(5), "child outlived the job");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
