//! Subprocess helper: argv lists only (no shell), optional stdin, timeout,
//! captured stdout/stderr and spinner ticks while waiting.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::ui::Ui;

#[derive(Clone, Debug, Default)]
pub struct RunOpts {
    /// Bytes written to the child's stdin (piped). `None` -> /dev/null.
    pub stdin: Option<Vec<u8>>,
    pub timeout: Option<Duration>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
    /// If true, `ui.spin_tick()` is called while waiting (no-op in plain mode).
    pub spin: bool,
}

impl RunOpts {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn stdin(mut self, data: Option<Vec<u8>>) -> Self {
        self.stdin = data;
        self
    }
    pub fn timeout(mut self, d: Duration) -> Self {
        self.timeout = Some(d);
        self
    }
    pub fn env(mut self, k: &str, v: &str) -> Self {
        self.env.push((k.to_string(), v.to_string()));
        self
    }
    pub fn cwd(mut self, p: PathBuf) -> Self {
        self.cwd = Some(p);
        self
    }
    pub fn spin(mut self, on: bool) -> Self {
        self.spin = on;
        self
    }
}

#[derive(Debug, Clone)]
pub struct CmdOutput {
    pub code: Option<i32>,
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
}

impl CmdOutput {
    pub fn stdout_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
    pub fn stderr_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
    /// stdout followed by stderr (handy for shell scripts using `2>&1` semantics).
    pub fn combined_lossy(&self) -> String {
        let mut s = self.stdout_lossy();
        if !self.stderr.is_empty() {
            if !s.is_empty() && !s.ends_with('\n') {
                s.push('\n');
            }
            s.push_str(&self.stderr_lossy());
        }
        s
    }
    /// Compact excerpt for error messages.
    pub fn excerpt(&self, max_chars: usize) -> String {
        let text = self.combined_lossy();
        let cleaned = text.trim();
        if cleaned.chars().count() <= max_chars {
            return cleaned.to_string();
        }
        let s: String = cleaned.chars().take(max_chars).collect();
        format!("{}…", s)
    }
}

/// Narrow spawn retry policy: only ETXTBSY ("Text file busy", a transient
/// condition when an executable/script is being written concurrently) is
/// retried; every other spawn error is returned immediately.
const SPAWN_ATTEMPTS: usize = 5;
const SPAWN_RETRY_DELAY: Duration = Duration::from_millis(15);

fn is_etxtbsy(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(libc::ETXTBSY)
}

pub(crate) fn spawn_retrying(cmd: &mut Command) -> std::io::Result<std::process::Child> {
    let mut attempt = 1;
    loop {
        match cmd.spawn() {
            Ok(child) => return Ok(child),
            Err(e) if is_etxtbsy(&e) && attempt < SPAWN_ATTEMPTS => {
                attempt += 1;
                thread::sleep(SPAWN_RETRY_DELAY);
            }
            Err(e) => return Err(e),
        }
    }
}

/// Spawn `argv` (program + args), capture output, honour timeout and tick the
/// UI spinner while waiting when `opts.spin` is set.
pub fn run(argv: &[String], opts: &RunOpts, mut ui: Option<&mut Ui>) -> Result<CmdOutput> {
    let Some(program) = argv.first() else {
        anyhow::bail!("empty command");
    };
    let mut cmd = Command::new(program);
    cmd.args(&argv[1..]);
    cmd.stdin(if opts.stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    if let Some(cwd) = &opts.cwd {
        cmd.current_dir(cwd);
    }
    for (k, v) in &opts.env {
        cmd.env(k, v);
    }
    let mut child =
        spawn_retrying(&mut cmd).with_context(|| format!("failed to spawn `{}`", program))?;

    let stdin_data = opts.stdin.clone();
    let writer = stdin_data.map(|data| {
        let mut stdin = child.stdin.take().expect("stdin piped");
        thread::spawn(move || {
            let _ = stdin.write_all(&data);
            // drop closes stdin
        })
    });

    let mut stdout_pipe = child.stdout.take().expect("stdout piped");
    let stdout_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buf);
        buf
    });
    let mut stderr_pipe = child.stderr.take().expect("stderr piped");
    let stderr_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buf);
        buf
    });

    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait()? {
            Some(st) => break Some(st),
            None => {
                if let Some(t) = opts.timeout {
                    if start.elapsed() >= t {
                        timed_out = true;
                        let _ = child.kill();
                        let _ = child.wait();
                        break None;
                    }
                }
                if opts.spin {
                    if let Some(ui) = ui.as_deref_mut() {
                        ui.spin_tick();
                    }
                    thread::sleep(Duration::from_millis(100));
                } else {
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
    };

    if let Some(w) = writer {
        let _ = w.join();
    }
    let stdout = stdout_thread.join().unwrap_or_default();
    let stderr = stderr_thread.join().unwrap_or_default();
    let code = status.and_then(|s| s.code());
    let success = status.map(|s| s.success()).unwrap_or(false) && !timed_out;
    Ok(CmdOutput {
        code,
        success,
        stdout,
        stderr,
        timed_out,
    })
}

/// Convenience wrapper with no spinner.
pub fn run_simple(argv: &[String], opts: &RunOpts) -> Result<CmdOutput> {
    run(argv, opts, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::UiOpts;

    #[test]
    fn captures_output_and_rc() {
        let argv = vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            "echo out; echo err >&2; exit 3".to_string(),
        ];
        let out = run_simple(&argv, &RunOpts::new()).unwrap();
        assert_eq!(out.code, Some(3));
        assert!(!out.success);
        assert_eq!(out.stdout_lossy().trim(), "out");
        assert_eq!(out.stderr_lossy().trim(), "err");
        assert!(!out.timed_out);
    }

    #[test]
    fn stdin_is_piped() {
        let argv = vec!["/bin/cat".to_string()];
        let out = run_simple(&argv, &RunOpts::new().stdin(Some(b"hello".to_vec()))).unwrap();
        assert!(out.success);
        assert_eq!(out.stdout_lossy(), "hello");
    }

    #[test]
    fn timeout_kills_child() {
        let argv = vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            "exec sleep 5".to_string(),
        ];
        let start = Instant::now();
        let out = run_simple(&argv, &RunOpts::new().timeout(Duration::from_millis(150))).unwrap();
        assert!(out.timed_out);
        assert!(!out.success);
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn large_output_does_not_deadlock() {
        // 2 MiB to stdout and stderr; reader threads must drain concurrently.
        let argv = vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            "yes 0123456789012345678901234567890123456789 | head -c 2000000; \
             yes abcdefghijklmnopqrstuvwxyz0123456789 | head -c 2000000 >&2"
                .to_string(),
        ];
        let out = run_simple(&argv, &RunOpts::new().timeout(Duration::from_secs(20))).unwrap();
        assert_eq!(out.stdout.len(), 2_000_000);
        assert_eq!(out.stderr.len(), 2_000_000);
    }

    #[test]
    fn missing_binary_is_error() {
        let argv = vec!["/nonexistent/googlelock-no-such-binary".to_string()];
        assert!(run_simple(&argv, &RunOpts::new()).is_err());
    }

    #[test]
    fn etxtbsy_predicate_matches_only_errno_26() {
        assert!(is_etxtbsy(&std::io::Error::from_raw_os_error(
            libc::ETXTBSY
        )));
        assert!(is_etxtbsy(&std::io::Error::from_raw_os_error(26)));
        for code in [1, 2, 11, 13, 22] {
            assert!(!is_etxtbsy(&std::io::Error::from_raw_os_error(code)));
        }
        assert!(!is_etxtbsy(&std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "missing"
        )));
    }

    #[test]
    fn spawn_retries_transient_etxtbsy() {
        // Executing a script that is still open for writing returns ETXTBSY on
        // Linux; the narrow retry succeeds once the writer closes the file.
        let dir = std::env::temp_dir().join(format!(
            "apkm-proc-etxtbsy-{}-{}",
            std::process::id(),
            crate::util::random_hex(4)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("held.sh");
        crate::util::atomic_write_mode(&script, b"#!/bin/sh\nexit 0\n", Some(0o755)).unwrap();
        let held = std::fs::OpenOptions::new()
            .write(true)
            .open(&script)
            .unwrap();
        let releaser = thread::spawn(move || {
            thread::sleep(Duration::from_millis(10));
            drop(held);
        });
        let mut cmd = Command::new(&script);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let res = spawn_retrying(&mut cmd);
        releaser.join().unwrap();
        let mut child = res.expect("ETXTBSY retry should succeed after the writer closes");
        assert!(child.wait().unwrap().success());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_etxtbsy_spawn_errors_are_not_retried() {
        let start = Instant::now();
        let mut cmd = Command::new("/nonexistent/apkm-no-such-binary");
        let err = spawn_retrying(&mut cmd).unwrap_err();
        assert!(!is_etxtbsy(&err));
        assert!(start.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn spin_mode_with_plain_ui_keeps_plain_output() {
        let (mut ui, buf) = Ui::for_test(UiOpts::plain());
        ui.step_start("Working");
        let argv = vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            "sleep 0.15; echo ok".to_string(),
        ];
        let out = run(&argv, &RunOpts::new().spin(true), Some(&mut ui)).unwrap();
        ui.step_finish(true, "Success");
        assert!(out.success);
        assert_eq!(out.stdout_lossy().trim(), "ok");
        let s = buf.contents();
        assert_eq!(s, "Working\n  ✓ Success\n");
    }
}
