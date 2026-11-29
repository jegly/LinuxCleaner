//! Messages between the app and the root helper.
//!
//! The app never sends paths or commands. It sends one of a fixed set of
//! actions, and the helper works out the files itself. That keeps the
//! helper useless to anything else that manages to talk to it.

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 1;
pub const HELPER_PATH: &str = "/usr/libexec/linuxcleaner/linuxcleaner-helper";
pub const POLKIT_ACTION: &str = "io.github.jegly.LinuxCleaner.helper";

pub const JOURNALD_DROPIN_DIR: &str = "/etc/systemd/journald.conf.d";
pub const JOURNALD_DROPIN: &str = "/etc/systemd/journald.conf.d/60-linuxcleaner.conf";

pub const MAX_REQUEST_BYTES: usize = 64 * 1024;
pub const MAX_ACTIONS: usize = 64;
pub const MAX_JOURNAL_DAYS: u32 = 3650;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum LogFamily {
    Syslog,
    Auth,
    Kernel,
    Packages,
    Login,
    Display,
    Firewall,
    Printing,
    Installer,
    Other,
}

impl LogFamily {
    pub const ALL: [LogFamily; 10] = [
        LogFamily::Syslog,
        LogFamily::Auth,
        LogFamily::Kernel,
        LogFamily::Login,
        LogFamily::Packages,
        LogFamily::Display,
        LogFamily::Firewall,
        LogFamily::Printing,
        LogFamily::Installer,
        LogFamily::Other,
    ];

    pub fn id(self) -> &'static str {
        match self {
            LogFamily::Syslog => "syslog",
            LogFamily::Auth => "auth",
            LogFamily::Kernel => "kernel",
            LogFamily::Packages => "packages",
            LogFamily::Login => "login",
            LogFamily::Display => "display",
            LogFamily::Firewall => "firewall",
            LogFamily::Printing => "printing",
            LogFamily::Installer => "installer",
            LogFamily::Other => "other",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            LogFamily::Syslog => "syslog",
            LogFamily::Auth => "auth.log",
            LogFamily::Kernel => "kern.log and dmesg",
            LogFamily::Packages => "apt and dpkg",
            LogFamily::Login => "wtmp, btmp and lastlog",
            LogFamily::Display => "Xorg and GDM",
            LogFamily::Firewall => "ufw",
            LogFamily::Printing => "CUPS",
            LogFamily::Installer => "Installer",
            LogFamily::Other => "Other logs in /var/log",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            LogFamily::Syslog => "General system messages from services and the desktop",
            LogFamily::Auth => "Logins, sudo use and SSH attempts",
            LogFamily::Kernel => "Kernel messages, hardware and driver events",
            LogFamily::Packages => "What was installed, upgraded or removed, and when",
            LogFamily::Login => "Records read by last, lastb and lastlog",
            LogFamily::Display => "Display server and login screen logs",
            LogFamily::Firewall => "Blocked and allowed connections",
            LogFamily::Printing => "Print jobs and printer errors",
            LogFamily::Installer => "Logs left over from installing Ubuntu",
            LogFamily::Other => "Anything else in /var/log that looks like a log",
        }
    }

    pub fn sensitive(self) -> bool {
        matches!(self, LogFamily::Auth | LogFamily::Login | LogFamily::Packages)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SystemAction {
    VarLog { family: LogFamily },
    Journal,
    CrashReports,
    AptCache,
    OldSnaps,
    TempFiles,
    SnapLeftover { name: String },
}

impl SystemAction {
    pub fn id(&self) -> String {
        match self {
            SystemAction::VarLog { family } => format!("varlog.{}", family.id()),
            SystemAction::Journal => "journal".into(),
            SystemAction::CrashReports => "crash".into(),
            SystemAction::AptCache => "apt-cache".into(),
            SystemAction::OldSnaps => "old-snaps".into(),
            SystemAction::TempFiles => "temp".into(),
            SystemAction::SnapLeftover { name } => format!("snap-leftover.{name}"),
        }
    }

    pub fn label(&self) -> String {
        match self {
            SystemAction::VarLog { family } => family.label().into(),
            SystemAction::Journal => "systemd journal".into(),
            SystemAction::CrashReports => "Crash reports and core dumps".into(),
            SystemAction::AptCache => "Downloaded packages".into(),
            SystemAction::OldSnaps => "Old snap revisions".into(),
            SystemAction::TempFiles => "Old temporary files".into(),
            SystemAction::SnapLeftover { name } => format!("/var/snap/{name}"),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        match self {
            SystemAction::SnapLeftover { name } if !valid_snap_name(name) => {
                Err(format!("invalid snap name {name:?}"))
            }
            _ => Ok(()),
        }
    }
}

/// Snap names are lowercase letters, digits and hyphens. Checking this
/// keeps a name from ever being a path like "../../etc".
pub fn valid_snap_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
}

pub fn valid_snap_revision(rev: &str) -> bool {
    let digits = rev.strip_prefix('x').unwrap_or(rev);
    !digits.is_empty() && digits.len() <= 12 && digits.bytes().all(|b| b.is_ascii_digit())
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
pub struct Retention {
    pub max_use_mb: Option<u32>,
    pub max_age_days: Option<u32>,
    pub volatile: bool,
}

impl Retention {
    pub fn validate(&self) -> Result<(), String> {
        if let Some(mb) = self.max_use_mb {
            if !(16..=1_000_000).contains(&mb) {
                return Err("journal size limit must be between 16 MB and 1 TB".into());
            }
        }
        if let Some(days) = self.max_age_days {
            if !(1..=MAX_JOURNAL_DAYS).contains(&days) {
                return Err(format!("journal age limit must be between 1 and {MAX_JOURNAL_DAYS} days"));
            }
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Op {
    Clean { actions: Vec<SystemAction> },
    SetRetention { retention: Retention },
    ClearRetention,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub version: u32,
    pub op: Op,
}

fn validate_actions(actions: &[SystemAction]) -> Result<(), String> {
    if actions.len() > MAX_ACTIONS {
        return Err("too many actions".into());
    }
    actions.iter().try_for_each(SystemAction::validate)
}

impl Request {
    pub fn new(op: Op) -> Request {
        Request { version: PROTOCOL_VERSION, op }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.version != PROTOCOL_VERSION {
            return Err(format!(
                "the helper speaks protocol {PROTOCOL_VERSION} but the app sent {}. Reinstall LinuxCleaner.",
                self.version
            ));
        }
        match &self.op {
            Op::Clean { actions } => validate_actions(actions),
            Op::SetRetention { retention } => retention.validate(),
            Op::ClearRetention => Ok(()),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ActionReport {
    pub id: String,
    pub label: String,
    /// Bytes the plan expected to free.
    pub planned: u64,
    /// Bytes actually freed.
    pub freed: u64,
    pub done: u32,
    pub notes: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Response {
    pub ok: bool,
    pub error: Option<String>,
    pub reports: Vec<ActionReport>,
}

impl Response {
    pub fn fail(msg: impl Into<String>) -> Response {
        Response { ok: false, error: Some(msg.into()), reports: Vec::new() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_names() {
        assert!(valid_snap_name("firefox"));
        assert!(valid_snap_name("gnome-42-2204"));
        assert!(!valid_snap_name("../etc"));
        assert!(!valid_snap_name("Firefox"));
        assert!(!valid_snap_name(""));
        assert!(!valid_snap_name("a/b"));
        assert!(valid_snap_revision("4793"));
        assert!(valid_snap_revision("x1"));
        assert!(!valid_snap_revision("12;rm"));
    }

    #[test]
    fn rejects_unknown_fields_and_paths() {
        let bad = r#"{"version":1,"op":{"type":"clean","actions":[{"kind":"var_log","family":"auth","path":"/etc"}]}}"#;
        assert!(serde_json::from_str::<Request>(bad).is_err());
        let bad = r#"{"version":1,"op":{"type":"clean","actions":[{"kind":"snap_leftover","name":"../../etc"}]}}"#;
        let req: Request = serde_json::from_str(bad).unwrap();
        assert!(req.validate().is_err());
        let good = r#"{"version":1,"op":{"type":"clean","actions":[{"kind":"var_log","family":"auth"},{"kind":"journal"}]}}"#;
        let req: Request = serde_json::from_str(good).unwrap();
        assert!(req.validate().is_ok());
    }

    #[test]
    fn roundtrip() {
        let req = Request::new(Op::Clean {
            actions: vec![SystemAction::Journal, SystemAction::VarLog { family: LogFamily::Auth }],
        });
        let s = serde_json::to_string(&req).unwrap();
        let back: Request = serde_json::from_str(&s).unwrap();
        assert!(back.validate().is_ok());
    }
}
