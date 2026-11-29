//! Starting the root helper from a process that has no network access.
//!
//! The GUI runs under a seccomp filter with no_new_privs set, which stops
//! it from running setuid programs like pkexec. So before the GUI starts,
//! the app forks. The parent stays unfiltered and does exactly one thing:
//! when the GUI sends a request over a private socket pair, it runs
//! `pkexec <helper>` with that request and sends back the reply. It does
//! not look at the request; the helper validates everything itself.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;

use linuxcleaner_core::protocol::{HELPER_PATH, MAX_REQUEST_BYTES};

const PKEXEC: &str = "/usr/bin/pkexec";
const MAX_REPLY_BYTES: usize = 8 * 1024 * 1024;

const REPLY_OK: u8 = 0;
const REPLY_CANCELLED: u8 = 1;
const REPLY_ERROR: u8 = 2;

fn write_frame(s: &mut UnixStream, tag: u8, body: &[u8]) -> io::Result<()> {
    s.write_all(&[tag])?;
    s.write_all(&(body.len() as u32).to_le_bytes())?;
    s.write_all(body)?;
    s.flush()
}

fn read_frame(s: &mut UnixStream, max: usize) -> io::Result<(u8, Vec<u8>)> {
    let mut tag = [0u8; 1];
    s.read_exact(&mut tag)?;
    let mut len = [0u8; 4];
    s.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
    }
    let mut body = vec![0u8; len];
    s.read_exact(&mut body)?;
    Ok((tag[0], body))
}

/// Runs in the unfiltered parent until the GUI goes away.
pub fn serve(mut sock: UnixStream) {
    while let Ok((_, request)) = read_frame(&mut sock, MAX_REQUEST_BYTES) {
        let (tag, body) = run_helper(&request);
        if write_frame(&mut sock, tag, &body).is_err() {
            break;
        }
    }
}

fn run_helper(request: &[u8]) -> (u8, Vec<u8>) {
    if !Path::new(HELPER_PATH).is_file() {
        return (REPLY_ERROR, format!("The helper is missing from {HELPER_PATH}. Reinstall LinuxCleaner.").into_bytes());
    }
    let child = Command::new(PKEXEC)
        .arg(HELPER_PATH)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return (REPLY_ERROR, format!("Could not start pkexec: {e}").into_bytes()),
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(request);
    }
    let mut out = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        let _ = stdout.take(MAX_REPLY_BYTES as u64).read_to_end(&mut out);
    }
    match child.wait() {
        // pkexec exits with 126 when the password dialog is dismissed and
        // 127 when authorization fails.
        Ok(status) if matches!(status.code(), Some(126) | Some(127)) && out.is_empty() => (REPLY_CANCELLED, Vec::new()),
        Ok(_) => (REPLY_OK, out),
        Err(e) => (REPLY_ERROR, e.to_string().into_bytes()),
    }
}

pub enum HelperError {
    Cancelled,
    Failed(String),
}

/// The GUI side of the socket pair.
pub struct Client {
    sock: Mutex<UnixStream>,
}

impl Client {
    pub fn new(sock: UnixStream) -> Client {
        Client { sock: Mutex::new(sock) }
    }

    pub fn request(&self, req: &linuxcleaner_core::protocol::Request) -> Result<linuxcleaner_core::protocol::Response, HelperError> {
        let body = serde_json::to_vec(req).map_err(|e| HelperError::Failed(e.to_string()))?;
        let mut sock = self.sock.lock().map_err(|_| HelperError::Failed("helper connection broken".into()))?;
        write_frame(&mut sock, 0, &body).map_err(|e| HelperError::Failed(e.to_string()))?;
        let (tag, reply) = read_frame(&mut sock, MAX_REPLY_BYTES).map_err(|e| HelperError::Failed(e.to_string()))?;
        match tag {
            REPLY_OK => serde_json::from_slice(&reply)
                .map_err(|_| HelperError::Failed("the helper sent back something unreadable".into())),
            REPLY_CANCELLED => Err(HelperError::Cancelled),
            _ => Err(HelperError::Failed(String::from_utf8_lossy(&reply).into_owned())),
        }
    }
}
