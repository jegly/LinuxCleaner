//! Plans and runs system cleaning actions.
//!
//! `plan` works without root, so the app can show sizes and previews. Some
//! folders can't be read as a normal user, which is noted in the plan. The
//! helper calls the same `plan` as root and then `execute`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rustix::fs::FileType;

use crate::protocol::{valid_snap_name, valid_snap_revision, ActionReport, LogFamily, SystemAction};
use crate::safefs::{disk_size, file_type, Report, Root};
use crate::util::format_size;

/// Programs the helper may run. Always called by absolute path with a
/// clean environment.
pub const JOURNALCTL: &str = "/usr/bin/journalctl";
pub const APT_GET: &str = "/usr/bin/apt-get";
pub const SNAP: &str = "/usr/bin/snap";
pub const SYSTEMCTL: &str = "/usr/bin/systemctl";
const ALLOWED_PROGRAMS: [&str; 4] = [JOURNALCTL, APT_GET, SNAP, SYSTEMCTL];

const VAR_LOG: &str = "/var/log";
const JOURNAL_DIRS: [&str; 2] = ["/var/log/journal", "/run/log/journal"];
const CRASH_DIRS: [&str; 3] = ["/var/crash", "/var/lib/systemd/coredump", "/var/lib/apport/coredump"];
const TEMP_DIRS: [&str; 2] = ["/tmp", "/var/tmp"];
const APT_ARCHIVES: &str = "/var/cache/apt/archives";
const SNAP_BLOBS: &str = "/var/lib/snapd/snaps";
const VAR_SNAP: &str = "/var/snap";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpKind {
    Delete,
    Truncate,
    Run(Vec<String>),
}

#[derive(Debug, Clone)]
pub struct PlannedOp {
    pub root: &'static str,
    pub rel: PathBuf,
    pub kind: OpKind,
    pub size: u64,
}

impl PlannedOp {
    pub fn describe(&self) -> String {
        let path = Path::new(self.root).join(&self.rel);
        match &self.kind {
            OpKind::Delete => format!("Delete {} ({})", path.display(), format_size(self.size)),
            OpKind::Truncate => format!("Empty {} ({})", path.display(), format_size(self.size)),
            OpKind::Run(argv) => format!("Run {}", argv.join(" ")),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub action: SystemAction,
    pub ops: Vec<PlannedOp>,
    pub total: u64,
    pub notes: Vec<String>,
}

impl Plan {
    fn new(action: &SystemAction) -> Plan {
        Plan { action: action.clone(), ops: Vec::new(), total: 0, notes: Vec::new() }
    }

    fn push(&mut self, op: PlannedOp) {
        self.total += op.size;
        self.ops.push(op);
    }


    pub fn report(&self) -> ActionReport {
        ActionReport {
            id: self.action.id(),
            label: self.action.label(),
            planned: self.total,
            notes: self.notes.clone(),
            ..Default::default()
        }
    }
}

/// True for rotated log files: syslog.1, auth.log.2.gz, dpkg.log.old,
/// messages-20261101 and so on.
pub fn is_rotated(name: &str) -> bool {
    let compressed = [".gz", ".xz", ".bz2", ".zst", ".lz4"].iter().any(|ext| name.ends_with(ext));
    if compressed || name.ends_with(".old") {
        return true;
    }
    let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if let Some((stem, tail)) = name.rsplit_once('.') {
        if !stem.is_empty() && all_digits(tail) {
            return true;
        }
    }
    // dateext style: messages-20261101
    matches!(name.rsplit_once('-'), Some((_, tail)) if tail.len() == 8 && all_digits(tail))
}

fn looks_like_log(name: &str) -> bool {
    name.contains(".log")
        || name.ends_with(".err")
        || name.ends_with(".out")
        || name.starts_with("log.")
        || is_rotated(name)
}

/// Which family a file under /var/log belongs to. None means we leave it
/// alone (the journal has its own action, README files are not logs).
pub fn family_of(rel: &Path) -> Option<LogFamily> {
    let mut parts = rel.components();
    let first = parts.next()?.as_os_str().to_str()?;
    let name = rel.file_name()?.to_str()?;
    let in_subdir = rel.components().count() > 1;

    if in_subdir {
        return match first {
            "journal" => None,
            "apt" | "unattended-upgrades" | "dist-upgrade" => Some(LogFamily::Packages),
            "cups" => Some(LogFamily::Printing),
            "gdm3" | "lightdm" | "sddm" => Some(LogFamily::Display),
            "installer" => Some(LogFamily::Installer),
            _ => Some(LogFamily::Other),
        };
    }

    let starts = |p: &str| name.starts_with(p);
    if starts("syslog") || starts("messages") || starts("user.log") || starts("daemon.log") || starts("debug") {
        Some(LogFamily::Syslog)
    } else if starts("auth.log") || starts("secure") || starts("sudo.log") {
        Some(LogFamily::Auth)
    } else if starts("kern.log") || starts("dmesg") || starts("boot.log") {
        Some(LogFamily::Kernel)
    } else if starts("dpkg.log") || starts("alternatives.log") || starts("bootstrap.log") || starts("aptitude") {
        Some(LogFamily::Packages)
    } else if starts("wtmp") || starts("btmp") || name == "lastlog" || name == "faillog" {
        Some(LogFamily::Login)
    } else if starts("Xorg.") || starts("sddm.log") {
        Some(LogFamily::Display)
    } else if starts("ufw.log") {
        Some(LogFamily::Firewall)
    } else if looks_like_log(name) {
        Some(LogFamily::Other)
    } else {
        None
    }
}

pub fn plan(action: &SystemAction) -> Plan {
    match action {
        SystemAction::VarLog { family } => plan_varlog(action, *family),
        SystemAction::Journal => plan_journal(action),
        SystemAction::CrashReports => plan_dirs(action, &CRASH_DIRS),
        SystemAction::TempFiles => plan_dirs(action, &TEMP_DIRS),
        SystemAction::AptCache => plan_apt(action),
        SystemAction::OldSnaps => plan_snaps(action),
        SystemAction::SnapLeftover { name } => plan_snap_leftover(action, name),
    }
}

fn plan_varlog(action: &SystemAction, family: LogFamily) -> Plan {
    let mut plan = Plan::new(action);
    let Ok(root) = Root::open(Path::new(VAR_LOG)) else {
        return plan;
    };
    let mut found = Vec::new();
    root.walk(Path::new(""), 8, &mut |rel, st| {
        if file_type(st) != FileType::RegularFile || family_of(rel) != Some(family) {
            return;
        }
        let name = rel.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let size = disk_size(st);
        if is_rotated(name) {
            found.push(PlannedOp { root: VAR_LOG, rel: rel.to_path_buf(), kind: OpKind::Delete, size });
        } else if st.st_size > 0 {
            found.push(PlannedOp { root: VAR_LOG, rel: rel.to_path_buf(), kind: OpKind::Truncate, size });
        }
    });
    found.sort_by(|a, b| a.rel.cmp(&b.rel));
    for op in found {
        plan.push(op);
    }
    plan
}

fn plan_journal(action: &SystemAction) -> Plan {
    let mut plan = Plan::new(action);
    let mut size = 0;
    for dir in JOURNAL_DIRS {
        if let Ok(root) = Root::open(Path::new(dir)) {
            if let Ok((s, _)) = root.usage(Path::new("")) {
                size += s;
            }
        }
    }
    plan.push(PlannedOp { root: "/", rel: PathBuf::new(), kind: OpKind::Run(vec![JOURNALCTL.into(), "--rotate".into()]), size: 0 });
    // The journal keeps the files it is writing to, so the real amount
    // freed is a bit less than the total.
    plan.push(PlannedOp { root: "/", rel: PathBuf::new(), kind: OpKind::Run(vec![JOURNALCTL.into(), "--vacuum-time=1s".into()]), size });
    plan
}

/// Plans deleting everything inside some directories. Anything that is a
/// different filesystem mounted inside them (a USB drive mounted under
/// /tmp, say) is left alone.
fn plan_dirs(action: &SystemAction, dirs: &[&'static str]) -> Plan {
    let mut plan = Plan::new(action);
    for dir in dirs {
        let Ok(root) = Root::open(Path::new(dir)) else { continue };
        let entries = match root.list(Path::new("")) {
            Ok(e) => e,
            Err(_) => continue,
        };
        let root_dev = root.stat(Path::new("")).map(|s| s.st_dev).ok();
        let mut ops = Vec::new();
        for (name, st) in entries {
            if Some(st.st_dev) != root_dev {
                continue;
            }
            let rel = PathBuf::from(&name);
            let size = match root.usage(&rel) {
                Ok((s, _)) => s,
                Err(_) => disk_size(&st),
            };
            ops.push(PlannedOp { root: dir, rel, kind: OpKind::Delete, size });
        }
        ops.sort_by(|a, b| a.rel.cmp(&b.rel));
        for op in ops {
            plan.push(op);
        }
    }
    plan
}

fn plan_apt(action: &SystemAction) -> Plan {
    let mut plan = Plan::new(action);
    let mut size = 0;
    if let Ok(root) = Root::open(Path::new(APT_ARCHIVES)) {
        root.walk(Path::new(""), 2, &mut |rel, st| {
            if file_type(st) == FileType::RegularFile && rel.extension().is_some_and(|e| e == "deb") {
                size += disk_size(st);
            }
        });
        }
    if size > 0 {
        plan.push(PlannedOp { root: "/", rel: PathBuf::new(), kind: OpKind::Run(vec![APT_GET.into(), "clean".into()]), size });
    }
    plan
}

/// Runs a fixed program with a clean environment and returns stdout.
fn run_capture(argv: &[&str]) -> Option<String> {
    if !ALLOWED_PROGRAMS.contains(&argv[0]) {
        return None;
    }
    let out = Command::new(argv[0])
        .args(&argv[1..])
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Installed snap names, or None if snapd isn't there.
pub fn installed_snaps() -> Option<HashSet<String>> {
    if !Path::new(SNAP).exists() {
        return None;
    }
    let text = run_capture(&[SNAP, "list", "--unicode=never", "--color=never"])?;
    Some(
        text.lines()
            .skip(1)
            .filter_map(|l| l.split_whitespace().next())
            .filter(|n| valid_snap_name(n))
            .map(str::to_string)
            .collect(),
    )
}

fn plan_snaps(action: &SystemAction) -> Plan {
    let mut plan = Plan::new(action);
    let Some(text) = run_capture(&[SNAP, "list", "--all", "--unicode=never", "--color=never"]) else {
        return plan;
    };
    let blobs = Root::open(Path::new(SNAP_BLOBS)).ok();
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 6 || !cols[cols.len() - 1].contains("disabled") {
            continue;
        }
        let (name, rev) = (cols[0], cols[2]);
        if !valid_snap_name(name) || !valid_snap_revision(rev) {
            continue;
        }
        let size = blobs
            .as_ref()
            .and_then(|r| r.stat(Path::new(&format!("{name}_{rev}.snap"))).ok())
            .map(|st| st.st_size as u64)
            .unwrap_or(0);
        plan.push(PlannedOp {
            root: "/",
            rel: PathBuf::new(),
            kind: OpKind::Run(vec![SNAP.into(), "remove".into(), name.into(), format!("--revision={rev}")]),
            size,
        });
    }
    plan
}

fn plan_snap_leftover(action: &SystemAction, name: &str) -> Plan {
    let mut plan = Plan::new(action);
    if !valid_snap_name(name) {
        return plan;
    }
    match installed_snaps() {
        Some(installed) if !installed.contains(name) => {}
        Some(_) => {
            plan.notes.push(format!("{name} is installed, so its data is kept"));
            return plan;
        }
        None => {
            plan.notes.push("Couldn't ask snapd which snaps are installed, so nothing was removed".into());
            return plan;
        }
    }
    if let Ok(root) = Root::open(Path::new(VAR_SNAP)) {
        if let Ok((size, _)) = root.usage(Path::new(name)) {
            plan.push(PlannedOp { root: VAR_SNAP, rel: PathBuf::from(name), kind: OpKind::Delete, size });
        }
    }
    plan
}

/// Leftover /var/snap folders for snaps that are no longer installed.
pub fn snap_system_leftovers() -> Vec<(String, u64)> {
    let Some(installed) = installed_snaps() else { return Vec::new() };
    let Ok(root) = Root::open(Path::new(VAR_SNAP)) else { return Vec::new() };
    let Ok(entries) = root.list(Path::new("")) else { return Vec::new() };
    let mut out = Vec::new();
    for (name, st) in entries {
        let Some(name) = name.to_str() else { continue };
        if file_type(&st) != FileType::Directory || !valid_snap_name(name) || installed.contains(name) {
            continue;
        }
        let size = root.usage(Path::new(name)).map(|(s, _)| s).unwrap_or(0);
        out.push((name.to_string(), size));
    }
    out.sort();
    out
}

/// Runs one of the allowed programs by absolute path with a clean
/// environment. Anything else is refused.
pub fn run_op(argv: &[String]) -> Result<(), String> {
    let Some(prog) = argv.first() else { return Err("empty command".into()) };
    if !ALLOWED_PROGRAMS.contains(&prog.as_str()) {
        return Err(format!("{prog} is not an allowed program"));
    }
    let out = Command::new(prog)
        .args(&argv[1..])
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{prog}: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let first = err.lines().find(|l| !l.trim().is_empty()).unwrap_or("failed");
        Err(format!("{}: {}", argv.join(" "), first.trim()))
    }
}

fn journal_usage() -> u64 {
    JOURNAL_DIRS
        .iter()
        .filter_map(|d| Root::open(Path::new(d)).ok())
        .filter_map(|r| r.usage(Path::new("")).ok())
        .map(|(s, _)| s)
        .sum()
}

/// Runs a plan. Meant for the helper, running as root.
pub fn execute(plan: &Plan) -> ActionReport {
    let mut report = plan.report();
    let mut total = Report::default();
    let journal_before = matches!(plan.action, SystemAction::Journal).then(journal_usage);

    let mut roots: Vec<(&'static str, Root)> = Vec::new();
    for op in &plan.ops {
        match &op.kind {
            OpKind::Run(argv) => match run_op(argv) {
                Ok(()) => {
                    total.removed += 1;
                    if journal_before.is_none() {
                        total.freed += op.size;
                    }
                }
                Err(e) => total.errors.push(e),
            },
            OpKind::Delete | OpKind::Truncate => {
                if !roots.iter().any(|(p, _)| *p == op.root) {
                    match Root::open(Path::new(op.root)) {
                        Ok(r) => roots.push((op.root, r)),
                        Err(e) => {
                            total.errors.push(crate::util::explain(&e, Path::new(op.root)));
                            continue;
                        }
                    }
                }
                let root = &roots.iter().find(|(p, _)| *p == op.root).unwrap().1;
                let r = if op.kind == OpKind::Delete { root.remove(&op.rel) } else { root.truncate(&op.rel) };
                total.merge(r);
            }
        }
    }
    if let Some(before) = journal_before {
        total.freed += before.saturating_sub(journal_usage());
    }
    report.freed = total.freed;
    report.done = total.removed;
    report.errors = total.errors;
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotated() {
        for n in ["syslog.1", "auth.log.2.gz", "dpkg.log.old", "messages-20261101", "kern.log.3.zst"] {
            assert!(is_rotated(n), "{n}");
        }
        for n in ["syslog", "auth.log", "kern.log", "Xorg.0.log", "lastlog"] {
            assert!(!is_rotated(n), "{n}");
        }
    }

    #[test]
    fn families() {
        let f = |p: &str| family_of(Path::new(p));
        assert_eq!(f("auth.log"), Some(LogFamily::Auth));
        assert_eq!(f("auth.log.1"), Some(LogFamily::Auth));
        assert_eq!(f("syslog.2.gz"), Some(LogFamily::Syslog));
        assert_eq!(f("wtmp"), Some(LogFamily::Login));
        assert_eq!(f("lastlog"), Some(LogFamily::Login));
        assert_eq!(f("apt/history.log"), Some(LogFamily::Packages));
        assert_eq!(f("journal/abc/system.journal"), None);
        assert_eq!(f("Xorg.0.log"), Some(LogFamily::Display));
        assert_eq!(f("README"), None);
        assert_eq!(f("fontconfig.log"), Some(LogFamily::Other));
        assert_eq!(f("samba/log.smbd"), Some(LogFamily::Other));
    }
}
