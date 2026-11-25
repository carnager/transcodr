//! Child-process helpers: cancellable runs, process-group signalling, and a global
//! registry so every external tool can be killed when the app quits.

use anyhow::{Context, Result, bail};
use std::collections::HashSet;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Shared cancellation flag. Cheap to clone; all clones see the same state.
#[derive(Clone, Default, Debug)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() { bail!(Cancelled) } else { Ok(()) }
    }
}

/// Error marker for user cancellation (use `err.is::<Cancelled>()` / `is_cancelled(&err)`).
#[derive(Debug)]
pub struct Cancelled;
impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled by user")
    }
}
impl std::error::Error for Cancelled {}

pub fn is_cancelled(err: &anyhow::Error) -> bool {
    err.chain().any(|e| e.is::<Cancelled>())
}

static LIVE: Mutex<Option<HashSet<i32>>> = Mutex::new(None);

fn register(pid: i32) {
    LIVE.lock().unwrap().get_or_insert_with(HashSet::new).insert(pid);
}
fn unregister(pid: i32) {
    if let Some(set) = LIVE.lock().unwrap().as_mut() {
        set.remove(&pid);
    }
}

/// Send a signal to a whole process group (children are spawned as group leaders).
pub fn signal_group(pid: i32, sig: i32) {
    if pid > 0 {
        unsafe {
            libc::kill(-pid, sig);
        }
    }
}

/// Kill every external process we started. Called on app shutdown.
pub fn kill_all() {
    let pids: Vec<i32> = LIVE.lock().unwrap().as_ref().map(|s| s.iter().copied().collect()).unwrap_or_default();
    for pid in pids {
        signal_group(pid, libc::SIGCONT);
        signal_group(pid, libc::SIGKILL);
    }
}

/// A spawned child in its own process group, registered for shutdown cleanup.
/// Dropping the guard kills the group if the process is still running.
pub struct ChildGuard {
    pub child: Child,
    pid: i32,
}

impl ChildGuard {
    pub fn spawn(cmd: &mut Command) -> Result<Self> {
        let program = cmd.get_program().to_string_lossy().into_owned();
        cmd.process_group(0);
        // If the thread that started the child dies (e.g. the app is killed), take the child with it.
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            });
        }
        let child = cmd.spawn().with_context(|| format!("could not start `{program}` (is it installed?)"))?;
        let pid = child.id() as i32;
        register(pid);
        Ok(Self { child, pid })
    }
    pub fn pid(&self) -> i32 {
        self.pid
    }
    /// SIGTERM, then SIGKILL if it hasn't exited within `grace`.
    pub fn terminate(&mut self, grace: Duration) {
        signal_group(self.pid, libc::SIGCONT);
        signal_group(self.pid, libc::SIGTERM);
        let t0 = Instant::now();
        while t0.elapsed() < grace {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        signal_group(self.pid, libc::SIGKILL);
        let _ = self.child.wait();
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            signal_group(self.pid, libc::SIGKILL);
            let _ = self.child.wait();
        }
        unregister(self.pid);
    }
}

#[derive(Debug)]
pub struct Output {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn ok(&self) -> bool {
        self.status.success()
    }
    /// Last `n` chars of stderr (or stdout if stderr is empty), for error messages.
    pub fn tail(&self, n: usize) -> String {
        let s = if self.stderr.trim().is_empty() { &self.stdout } else { &self.stderr };
        let s = s.trim();
        let start = s.char_indices().rev().nth(n.saturating_sub(1)).map(|(i, _)| i).unwrap_or(0);
        s[start..].to_string()
    }
}

/// Run a command to completion, capturing stdout/stderr (stdin is closed).
/// Returns `Err(Cancelled)` if `cancel` fires, or an error on timeout.
pub fn run(cmd: &mut Command, cancel: &Cancel, timeout: Option<Duration>) -> Result<Output> {
    run_input(cmd, None, cancel, timeout)
}

/// Like `run`, but writes `input` to the child's stdin (then closes it).
pub fn run_input(cmd: &mut Command, input: Option<Vec<u8>>, cancel: &Cancel, timeout: Option<Duration>) -> Result<Output> {
    cancel.check()?;
    cmd.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut g = ChildGuard::spawn(cmd)?;
    if let (Some(data), Some(mut stdin)) = (input, g.child.stdin.take()) {
        thread::spawn(move || {
            use std::io::Write;
            let _ = stdin.write_all(&data);
        });
    }
    let mut out_pipe = g.child.stdout.take().unwrap();
    let mut err_pipe = g.child.stderr.take().unwrap();
    let t_out = thread::spawn(move || {
        let mut v = Vec::new();
        let _ = out_pipe.read_to_end(&mut v);
        v
    });
    let t_err = thread::spawn(move || {
        let mut v = Vec::new();
        let _ = err_pipe.read_to_end(&mut v);
        v
    });
    let t0 = Instant::now();
    let status = loop {
        if let Some(st) = g.child.try_wait()? {
            break st;
        }
        if cancel.is_cancelled() {
            g.terminate(Duration::from_secs(2));
            bail!(Cancelled);
        }
        if let Some(to) = timeout
            && t0.elapsed() > to {
                g.terminate(Duration::from_secs(2));
                bail!("`{}` timed out after {}s", cmd.get_program().to_string_lossy(), to.as_secs());
            }
        thread::sleep(Duration::from_millis(40));
    };
    let stdout = String::from_utf8_lossy(&t_out.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&t_err.join().unwrap_or_default()).into_owned();
    Ok(Output { status, stdout, stderr })
}

/// Is an executable on PATH?
pub fn which(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_captures_output() {
        let out = run(Command::new("sh").args(["-c", "echo hi; echo err >&2"]), &Cancel::new(), None).unwrap();
        assert!(out.ok());
        assert_eq!(out.stdout.trim(), "hi");
        assert_eq!(out.stderr.trim(), "err");
    }

    #[test]
    fn run_is_cancellable() {
        let c = Cancel::new();
        let c2 = c.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            c2.cancel();
        });
        let t0 = Instant::now();
        let err = run(Command::new("sleep").arg("30"), &c, None).unwrap_err();
        assert!(is_cancelled(&err));
        assert!(t0.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn run_times_out() {
        let err = run(Command::new("sleep").arg("30"), &Cancel::new(), Some(Duration::from_millis(200))).unwrap_err();
        assert!(err.to_string().contains("timed out"));
    }
}
