//! Everything the app can clean, as one flat list.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use linuxcleaner_core::protocol::{LogFamily, SystemAction};
use linuxcleaner_core::safefs::Root;
use linuxcleaner_core::system;
use linuxcleaner_core::util::format_size;
use serde::Deserialize;

use crate::home::{self, CleanerDef};
use crate::leftovers;

#[derive(Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Section {
    SystemLogs,
    Journal,
    Crash,
    SystemCaches,
    Browsers,
    Privacy,
    Apps,
    Leftovers,
}

impl Section {
    pub const ALL: [Section; 8] = [
        Section::SystemLogs,
        Section::Journal,
        Section::Crash,
        Section::SystemCaches,
        Section::Browsers,
        Section::Privacy,
        Section::Apps,
        Section::Leftovers,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Section::SystemLogs => "system-logs",
            Section::Journal => "journal",
            Section::Crash => "crash",
            Section::SystemCaches => "system-caches",
            Section::Browsers => "browsers",
            Section::Privacy => "privacy",
            Section::Apps => "apps",
            Section::Leftovers => "leftovers",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Section::SystemLogs => "System logs",
            Section::Journal => "Journal",
            Section::Crash => "Crash reports",
            Section::SystemCaches => "System caches",
            Section::Browsers => "Browsers",
            Section::Privacy => "Privacy traces",
            Section::Apps => "App caches",
            Section::Leftovers => "Leftovers",
        }
    }
}

#[derive(Clone)]
pub enum Kind {
    Home(Arc<CleanerDef>),
    System(SystemAction),
    Leftover(PathBuf),
}

#[derive(Clone)]
pub struct Item {
    pub section: Section,
    pub name: String,
    pub detail: String,
    pub default_on: bool,
    pub kind: Kind,
}

fn family_paths(f: LogFamily) -> &'static str {
    match f {
        LogFamily::Syslog => "/var/log/syslog*",
        LogFamily::Auth => "/var/log/auth.log*",
        LogFamily::Kernel => "/var/log/kern.log*, dmesg*",
        LogFamily::Packages => "/var/log/apt, dpkg.log*",
        LogFamily::Login => "/var/log/wtmp, btmp, lastlog",
        LogFamily::Display => "/var/log/Xorg.*, gdm3",
        LogFamily::Firewall => "/var/log/ufw.log*",
        LogFamily::Printing => "/var/log/cups",
        LogFamily::Installer => "/var/log/installer",
        LogFamily::Other => "/var/log/*",
    }
}

fn system(section: Section, name: &str, detail: &str, on: bool, action: SystemAction) -> Item {
    Item { section, name: name.into(), detail: detail.into(), default_on: on, kind: Kind::System(action) }
}

pub fn build(home: &Path) -> Vec<Item> {
    let mut items = Vec::new();
    for f in LogFamily::ALL {
        items.push(system(Section::SystemLogs, f.label(), family_paths(f), true, SystemAction::VarLog { family: f }));
    }
    items.push(system(Section::Journal, "systemd journal", "/var/log/journal", true, SystemAction::Journal));
    items.push(system(
        Section::Crash,
        "Crash reports and core dumps",
        "/var/crash, /var/lib/systemd/coredump",
        true,
        SystemAction::CrashReports,
    ));
    items.push(system(Section::SystemCaches, "Downloaded packages", "/var/cache/apt/archives", true, SystemAction::AptCache));
    items.push(system(Section::SystemCaches, "Old snap revisions", "/var/lib/snapd/snaps", true, SystemAction::OldSnaps));
    items.push(system(Section::SystemCaches, "Temporary files", "/tmp, /var/tmp", false, SystemAction::TempFiles));

    for def in home::load() {
        if home::exists(&def, home) {
            items.push(Item {
                section: def.section,
                name: def.name.clone(),
                detail: def.detail.clone(),
                default_on: def.default,
                kind: Kind::Home(Arc::new(def)),
            });
        }
    }

    for l in leftovers::find(home) {
        let name = l.rel.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let detail = if l.exact {
            format!("~/{}  (not installed)", l.rel.display())
        } else {
            format!("~/{}", l.rel.display())
        };
        items.push(Item { section: Section::Leftovers, name, detail, default_on: false, kind: Kind::Leftover(l.rel) });
    }
    for (name, _) in system::snap_system_leftovers() {
        items.push(system(
            Section::Leftovers,
            &name,
            &format!("/var/snap/{name}  (not installed)"),
            false,
            SystemAction::SnapLeftover { name: name.clone() },
        ));
    }
    items
}

pub fn size_of(kind: &Kind, home: &Path) -> u64 {
    match kind {
        Kind::Home(def) => Root::open(home).map(|r| home::plan(def, &r).iter().map(|o| o.size).sum()).unwrap_or(0),
        Kind::System(action) => system::plan(action).total,
        Kind::Leftover(rel) => Root::open(home).and_then(|r| r.usage(rel)).map(|(s, _)| s).unwrap_or(0),
    }
}

/// What cleaning an item would do, one line per operation.
pub fn preview(item: &Item, home: &Path) -> Vec<String> {
    match &item.kind {
        Kind::Home(def) => match Root::open(home) {
            Ok(root) => home::plan(def, &root).iter().map(home::describe).collect(),
            Err(e) => vec![e.to_string()],
        },
        Kind::System(action) => {
            system::plan(action).ops.iter().map(|o| o.describe()).collect()
        }
        Kind::Leftover(rel) => {
            let size = size_of(&item.kind, home);
            vec![format!("Delete ~/{} ({})", rel.display(), format_size(size))]
        }
    }
}
