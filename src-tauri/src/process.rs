//! Bounded, non-shell child processes. The caller selects a trusted executable.
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

pub struct Output {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub success: bool,
}

pub fn command(exe: &Path) -> Command {
    let mut command = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    // Do not allow inherited Git repository/config overrides to redirect reads or execute monitors.
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(key);
        }
    }
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .stdin(Stdio::null());
    command
}

fn drain<R: Read + Send + 'static>(
    mut stream: R,
    used: Arc<AtomicUsize>,
    overflow: Arc<AtomicBool>,
    max_bytes: usize,
) -> mpsc::Receiver<Result<Vec<u8>, ()>> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut buffer = [0_u8; 4096];
        loop {
            match stream.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    let before = used.fetch_add(count, Ordering::Relaxed);
                    if before.saturating_add(count) > max_bytes {
                        overflow.store(true, Ordering::Relaxed);
                    } else {
                        bytes.extend_from_slice(&buffer[..count]);
                    }
                }
                Err(_) => {
                    let _ = sender.send(Err(()));
                    return;
                }
            }
        }
        let _ = sender.send(Ok(bytes));
    });
    receiver
}

pub fn run(
    exe: &Path,
    args: &[&str],
    timeout: Duration,
    max_bytes: usize,
) -> Result<Output, String> {
    if !exe.is_absolute() || !exe.is_file() {
        return Err("Trusted executable is unavailable".into());
    }
    let mut child = command(exe)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "Could not start trusted executable")?;
    let used = Arc::new(AtomicUsize::new(0));
    let overflow = Arc::new(AtomicBool::new(false));
    let stdout = drain(
        child.stdout.take().unwrap(),
        used.clone(),
        overflow.clone(),
        max_bytes,
    );
    let stderr = drain(
        child.stderr.take().unwrap(),
        used,
        overflow.clone(),
        max_bytes,
    );
    let started = Instant::now();
    let status = loop {
        let failure = if overflow.load(Ordering::Relaxed) {
            Some("Process output exceeded the safety limit")
        } else if started.elapsed() >= timeout {
            Some("Process timed out")
        } else {
            None
        };
        if let Some(message) = failure {
            let _ = child.kill();
            let _ = child.wait();
            return Err(message.into());
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("Could not observe child process".into());
            }
        }
    };
    // Bound pipe completion as well: an unexpected inherited pipe cannot hang the host.
    let stdout = stdout
        .recv_timeout(Duration::from_millis(250))
        .map_err(|_| "Process stdout did not close")?
        .map_err(|_| "Could not read process stdout")?;
    let stderr = stderr
        .recv_timeout(Duration::from_millis(250))
        .map_err(|_| "Process stderr did not close")?
        .map_err(|_| "Could not read process stderr")?;
    if overflow.load(Ordering::Relaxed) {
        return Err("Process output exceeded the safety limit".into());
    }
    Ok(Output {
        stdout,
        stderr,
        success: status.success(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_missing_or_relative_executable() {
        assert!(run(Path::new("git.exe"), &[], Duration::from_secs(1), 100).is_err());
        assert!(
            run(
                Path::new("C:\\no-such-raishin-tool.exe"),
                &[],
                Duration::from_secs(1),
                100
            )
            .is_err()
        );
    }

    #[test]
    fn bounds_process_output() {
        let git = Path::new("C:\\Program Files\\Git\\cmd\\git.exe");
        let output = run(git, &["--version"], Duration::from_secs(3), 4096).unwrap();
        assert!(output.success);
        assert!(output.stdout.starts_with(b"git version "));
        assert!(run(git, &["--version"], Duration::from_secs(3), 1).is_err());
        assert!(run(git, &["--version"], Duration::ZERO, 4096).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn terminates_a_slow_synthetic_process() {
        let started = Instant::now();
        // Fixed, synthetic sleep only; no repository content or user command enters this test.
        let result = run(
            Path::new("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"),
            &[
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "[Threading.Thread]::Sleep(5000)",
            ],
            Duration::from_millis(150),
            4096,
        );
        assert_eq!(result.err().as_deref(), Some("Process timed out"));
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
