//! Running a provider program: one process per operation, JSON on stdin, one JSON object on
//! stdout, a time limit and output caps. Compiled out of the web build, where nothing may spawn.
//!
//! Like the Tesseract integration, the program path is only ever the user's own setting; it is
//! started by absolute path with a fixed argument (the operation name) and no shell.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::Error;
use crate::protocol::ProviderError;

/// How much stdout a run may write.
pub const MAX_STDOUT: u64 = 1024 * 1024;
/// How much of stderr is kept (its end).
pub const MAX_STDERR: u64 = 64 * 1024;
/// How much stdin the host writes.
pub const MAX_STDIN: usize = 1024 * 1024;
/// How long to wait for the output readers after the program has ended.
const DRAIN: Duration = Duration::from_secs(2);

/// An operation of the protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Describe,
    Submit,
    Status,
    Fetch,
    Cancel,
}

impl Operation {
    /// The subcommand the program is started with.
    pub fn name(self) -> &'static str {
        match self {
            Operation::Describe => "describe",
            Operation::Submit => "submit",
            Operation::Status => "status",
            Operation::Fetch => "fetch",
            Operation::Cancel => "cancel",
        }
    }

    /// How long a run may take before it is stopped.
    pub fn timeout(self) -> Duration {
        Duration::from_secs(match self {
            Operation::Describe | Operation::Status => 30,
            Operation::Cancel => 60,
            Operation::Submit | Operation::Fetch => 180,
        })
    }
}

/// Whether `program` is a usable program location: an absolute path to an existing, executable file.
pub fn program_is_usable(program: &Path) -> Result<(), String> {
    if !program.is_absolute() {
        return Err("the path must be absolute".into());
    }
    let meta = std::fs::metadata(program).map_err(|e| format!("{} can't be read ({e})", program.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a file", program.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Err(format!("{} is not executable", program.display()));
        }
    }
    Ok(())
}

/// Reads at most `cap` bytes of `reader` (stdout) or keeps the last `cap` bytes (stderr).
fn read_capped(mut reader: impl Read, cap: u64, keep_tail: bool, exceeded: mpsc::Sender<()>) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut buf = [0u8; 8192];
    let mut total = 0u64;
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                total += n as u64;
                out.extend_from_slice(&buf[..n]);
                if keep_tail {
                    if out.len() as u64 > cap {
                        let cut = out.len() - cap as usize;
                        out.drain(..cut);
                    }
                } else if total > cap {
                    let _ = exceeded.send(());
                    out.truncate(cap as usize);
                    break;
                }
            }
        }
    }
    out
}

/// What a finished run left.
struct Finished {
    code: Option<i32>,
    success: bool,
    stdout: Vec<u8>,
    stderr: String,
}

/// Runs `program operation` with `input` on stdin and collects what it writes.
fn run_process(program: &Path, operation: Operation, input: &[u8], timeout: Duration) -> Result<Finished, Error> {
    if input.len() > MAX_STDIN {
        return Err(Error::InvalidRequest("the request is larger than the protocol allows".into()));
    }
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // CREATE_NO_WINDOW: a console program started by a GUI app would flash a console window.
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .arg(operation.name())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::Spawn(format!("{} ({e})", program.display())))?;
    let (exceeded_tx, exceeded_rx) = mpsc::channel();
    let stdout = child.stdout.take().ok_or_else(|| Error::Spawn("no output pipe".into()))?;
    let stderr = child.stderr.take().ok_or_else(|| Error::Spawn("no error pipe".into()))?;
    let (out_tx, out_rx) = mpsc::channel();
    let (err_tx, err_rx) = mpsc::channel();
    let tx = exceeded_tx.clone();
    std::thread::spawn(move || {
        let _ = out_tx.send(read_capped(stdout, MAX_STDOUT, false, tx));
    });
    std::thread::spawn(move || {
        let _ = err_tx.send(read_capped(stderr, MAX_STDERR, true, exceeded_tx));
    });
    // The request goes in on its own thread: a program that answers before it has read everything
    // must not block the host.
    if let Some(mut stdin) = child.stdin.take() {
        let input = input.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
            // Dropping closes the pipe, which is what ends the request for the provider.
        });
    }
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if exceeded_rx.try_recv().is_ok() {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Error::OutputTooLarge(MAX_STDOUT));
                }
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Error::Timeout(timeout.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Failed { code: None, stderr: format!("waiting for the program failed: {e}") });
            }
        }
    };
    if exceeded_rx.try_recv().is_ok() {
        return Err(Error::OutputTooLarge(MAX_STDOUT));
    }
    // A grandchild that keeps a pipe open must not hold the host: wait a little, then go on with what there is.
    let stdout = out_rx.recv_timeout(DRAIN).unwrap_or_default();
    let stderr = err_rx.recv_timeout(DRAIN).unwrap_or_default();
    if exceeded_rx.try_recv().is_ok() {
        return Err(Error::OutputTooLarge(MAX_STDOUT));
    }
    Ok(Finished { code: status.code(), success: status.success(), stdout, stderr: tail_text(&stderr) })
}

/// The last lines of stderr as one short line of text for a message.
fn tail_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let tail = lines.iter().rev().take(3).rev().copied().collect::<Vec<_>>().join(" / ");
    tail.chars().filter(|c| !c.is_control()).take(500).collect()
}

/// Runs one operation: the request object in, the answer object out.
///
/// Exit 0 with a JSON object that has no `error` member is success. Any other outcome is an
/// error: the provider's own error object when it wrote one, otherwise the exit code and the end
/// of its stderr.
pub fn run(program: &Path, operation: Operation, request: &Value, timeout: Option<Duration>) -> Result<Value, Error> {
    let input = serde_json::to_vec(request).map_err(|e| Error::Io(format!("the request could not be written: {e}")))?;
    let finished = run_process(program, operation, &input, timeout.unwrap_or_else(|| operation.timeout()))?;
    let parsed: Result<Value, _> = serde_json::from_slice(&finished.stdout);
    if !finished.success {
        if let Ok(Value::Object(object)) = &parsed
            && let Some(error) = object.get("error")
            && let Ok(error) = serde_json::from_value::<ProviderError>(error.clone())
        {
            return Err(Error::Provider(error));
        }
        return Err(Error::Failed { code: finished.code, stderr: finished.stderr });
    }
    match parsed {
        Ok(value @ Value::Object(_)) => {
            if value.get("error").is_some() {
                return Err(Error::Protocol("the provider reported success and an error together".into()));
            }
            Ok(value)
        }
        Ok(_) => Err(Error::Protocol("the answer is not a JSON object".into())),
        Err(e) => Err(Error::Protocol(format!("the answer is not JSON ({e})"))),
    }
}

/// A fresh private directory under the system temp dir, deleted with its contents when dropped.
/// On Unix it is created owner-only, so documents inside are private.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn create() -> Result<TempDir, Error> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        for _ in 0..4 {
            let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("pdfcraft-sign-{}-{nanos}-{seq}", std::process::id()));
            match builder.create(&path) {
                Ok(()) => return Ok(TempDir { path }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(Error::Io(format!("creating a private folder failed: {e}"))),
            }
        }
        Err(Error::Io("creating a private folder failed: every name was taken".into()))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
