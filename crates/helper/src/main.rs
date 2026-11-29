//! LinuxCleaner root helper.
//!
//! Started by the app through pkexec, so polkit asks for the password.
//! It reads one JSON request on stdin, does it, writes one JSON response
//! on stdout and exits. It takes no arguments, never runs in the
//! background, and only knows three requests: clean a fixed set of system
//! actions, set journal limits, and remove journal limits. It has no
//! network access, enforced by a seccomp filter.

use std::ffi::CString;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::Path;

use linuxcleaner_core::protocol::{
    Op, Request, Response, Retention, JOURNALD_DROPIN, JOURNALD_DROPIN_DIR, MAX_REQUEST_BYTES,
};
use linuxcleaner_core::system::{self, SYSTEMCTL};
use linuxcleaner_core::util::{explain, format_size};

fn main() {
    let response = run();
    let ok = response.ok;
    let out = serde_json::to_string(&response).unwrap_or_else(|_| r#"{"ok":false}"#.into());
    let mut stdout = io::stdout().lock();
    let _ = stdout.write_all(out.as_bytes());
    let _ = stdout.write_all(b"\n");
    let _ = stdout.flush();
    std::process::exit(if ok { 0 } else { 1 });
}

fn run() -> Response {
    if std::env::args_os().count() != 1 {
        return Response::fail("the helper takes no arguments");
    }
    if !rustix::process::geteuid().is_root() {
        return Response::fail("the helper must run as root");
    }
    // pkexec sets PKEXEC_UID to the user who asked. Requiring it means the
    // helper only runs after polkit has checked the password.
    let Some(caller) = std::env::var("PKEXEC_UID").ok().and_then(|v| v.parse::<u32>().ok()) else {
        return Response::fail("the helper must be started through pkexec");
    };
    unsafe { libc::umask(0o022) };
    // No network for the helper or anything it runs.
    if let Err(e) = linuxcleaner_core::nonet::install() {
        return Response::fail(format!("could not turn off network access: {e}"));
    }

    let mut buf = Vec::new();
    if io::stdin().lock().take(MAX_REQUEST_BYTES as u64 + 1).read_to_end(&mut buf).is_err() {
        return Response::fail("could not read the request");
    }
    if buf.len() > MAX_REQUEST_BYTES {
        return Response::fail("request too large");
    }
    let request: Request = match serde_json::from_slice(&buf) {
        Ok(r) => r,
        Err(e) => return Response::fail(format!("bad request: {e}")),
    };
    if let Err(e) = request.validate() {
        return Response::fail(e);
    }

    match request.op {
        Op::Clean { actions } => clean(caller, &actions),
        Op::SetRetention { retention } => {
            audit(&format!("uid {caller} set journal limits {retention:?}"));
            done(set_retention(&retention))
        }
        Op::ClearRetention => {
            audit(&format!("uid {caller} removed journal limits"));
            done(clear_retention())
        }
    }
}

fn clean(caller: u32, actions: &[linuxcleaner_core::protocol::SystemAction]) -> Response {
    let mut response = Response { ok: true, ..Default::default() };
    for action in actions {
        let plan = system::plan(action);
        response.reports.push(system::execute(&plan));
    }
    let freed: u64 = response.reports.iter().map(|r| r.freed).sum();
    let ids: Vec<String> = response.reports.iter().map(|r| r.id.clone()).collect();
    audit(&format!(
        "uid {caller} cleaned {}, freed {}",
        ids.join(", "),
        format_size(freed)
    ));
    response
}

fn done(result: Result<(), String>) -> Response {
    match result {
        Ok(()) => Response { ok: true, ..Default::default() },
        Err(e) => Response::fail(e),
    }
}

/// One line in the system log for every run. A cleaner with root rights
/// should leave a record that it ran, even if it then cleans that log.
fn audit(msg: &str) {
    let Ok(text) = CString::new(msg.replace('\0', "")) else { return };
    unsafe {
        libc::openlog(c"linuxcleaner-helper".as_ptr(), libc::LOG_PID, libc::LOG_AUTHPRIV);
        libc::syslog(libc::LOG_NOTICE, c"%s".as_ptr(), text.as_ptr());
        libc::closelog();
    }
}

fn retention_file(r: &Retention) -> String {
    let mut s = String::from("# Written by LinuxCleaner. Delete this file to go back to the defaults.\n[Journal]\n");
    if let Some(mb) = r.max_use_mb {
        s.push_str(&format!("SystemMaxUse={mb}M\n"));
    }
    if let Some(days) = r.max_age_days {
        s.push_str(&format!("MaxRetentionSec={days}day\n"));
    }
    if r.volatile {
        s.push_str("Storage=volatile\n");
    }
    s
}

fn set_retention(r: &Retention) -> Result<(), String> {
    write_root_file(Path::new(JOURNALD_DROPIN_DIR), Path::new(JOURNALD_DROPIN), &retention_file(r))?;
    restart_journald()
}

fn clear_retention() -> Result<(), String> {
    match fs::remove_file(JOURNALD_DROPIN) {
        Ok(()) => restart_journald(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(explain(&e, Path::new(JOURNALD_DROPIN))),
    }
}

fn restart_journald() -> Result<(), String> {
    system::run_op(&[SYSTEMCTL.into(), "restart".into(), "systemd-journald.service".into()])
}

/// Writes a small config file owned by root. The folder must be a real
/// directory owned by root that only root can write to, the temp file is
/// created fresh without following links, and the final rename is atomic.
fn write_root_file(dir: &Path, path: &Path, contents: &str) -> Result<(), String> {
    match DirBuilder::new().recursive(true).mode(0o755).create(dir) {
        Ok(()) => {}
        Err(e) => return Err(explain(&e, dir)),
    }
    let meta = fs::symlink_metadata(dir).map_err(|e| explain(&e, dir))?;
    if !meta.file_type().is_dir() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
        return Err(format!("{}: refusing to write, the folder is not a root-only directory", dir.display()));
    }

    let tmp = path.with_extension("conf.tmp");
    match fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(explain(&e, &tmp)),
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&tmp)
        .map_err(|e| explain(&e, &tmp))?;
    file.write_all(contents.as_bytes()).map_err(|e| explain(&e, &tmp))?;
    file.sync_all().map_err(|e| explain(&e, &tmp))?;
    drop(file);
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        explain(&e, path)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retention_text() {
        let r = Retention { max_use_mb: Some(200), max_age_days: Some(7), volatile: false };
        let t = retention_file(&r);
        assert!(t.contains("SystemMaxUse=200M"));
        assert!(t.contains("MaxRetentionSec=7day"));
        assert!(!t.contains("Storage"));
    }
}
