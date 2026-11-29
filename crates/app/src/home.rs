//! Cleaning inside the user's home folder. Runs as the user, no helper.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use linuxcleaner_core::safefs::{disk_size, file_type, Report, Root};
use rustix::fs::FileType;
use serde::Deserialize;

use crate::items::Section;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Defs {
    #[serde(default)]
    cleaner: Vec<CleanerDef>,
    #[serde(default)]
    chromium: Vec<ChromiumDef>,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct CleanerDef {
    #[cfg_attr(not(test), allow(dead_code))]
    pub id: String,
    pub section: Section,
    pub name: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub default: bool,
    #[serde(default)]
    pub running: Vec<String>,
    pub targets: Vec<Target>,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub path: String,
    pub mode: Mode,
    #[serde(default)]
    pub exclude: Vec<String>,
}

#[derive(Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    Contents,
    Delete,
    Truncate,
    FirefoxHistory,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChromiumDef {
    id: String,
    name: String,
    running: Vec<String>,
    config: Vec<String>,
    cache: Vec<String>,
}

const CHROMIUM_HISTORY: [&str; 9] = [
    "History",
    "History-journal",
    "Visited Links",
    "Top Sites",
    "Top Sites-journal",
    "Shortcuts",
    "Shortcuts-journal",
    "Network Action Predictor",
    "Network Action Predictor-journal",
];
const CHROMIUM_COOKIES: [&str; 4] = ["Cookies", "Cookies-journal", "Network/Cookies", "Network/Cookies-journal"];
const CHROMIUM_SESSION_FILES: [&str; 4] = ["Current Session", "Last Session", "Current Tabs", "Last Tabs"];

fn chromium_cleaners(c: &ChromiumDef) -> Vec<CleanerDef> {
    let make = |suffix: &str, name: String, detail: String, targets: Vec<Target>, default: bool| CleanerDef {
        id: format!("{}-{suffix}", c.id),
        section: Section::Browsers,
        name,
        detail,
        default,
        running: c.running.clone(),
        targets,
    };
    let t = |path: String, mode: Mode| Target { path, mode, exclude: Vec::new() };
    let mut cache = Vec::new();
    let mut history = Vec::new();
    let mut cookies = Vec::new();
    let mut sessions = Vec::new();
    for dir in &c.cache {
        cache.push(t(dir.clone(), Mode::Contents));
    }
    for cfg in &c.config {
        cache.push(t(format!("{cfg}/*/GPUCache"), Mode::Contents));
        cache.push(t(format!("{cfg}/*/Code Cache"), Mode::Contents));
        for f in CHROMIUM_HISTORY {
            history.push(t(format!("{cfg}/*/{f}"), Mode::Delete));
        }
        for f in CHROMIUM_COOKIES {
            cookies.push(t(format!("{cfg}/*/{f}"), Mode::Delete));
        }
        sessions.push(t(format!("{cfg}/*/Sessions"), Mode::Contents));
        for f in CHROMIUM_SESSION_FILES {
            sessions.push(t(format!("{cfg}/*/{f}"), Mode::Delete));
        }
    }
    let where_ = c.config.first().cloned().unwrap_or_default();
    vec![
        make("cache", format!("{} cache", c.name), c.cache.first().cloned().unwrap_or_default(), cache, true),
        make("history", format!("{} history", c.name), where_.clone(), history, false),
        make("cookies", format!("{} cookies", c.name), "Signs you out of websites".into(), cookies, false),
        make("session", format!("{} open tabs", c.name), where_, sessions, false),
    ]
}

pub fn load() -> Vec<CleanerDef> {
    let defs: Defs = toml::from_str(include_str!("../../../data/cleaners.toml"))
        .expect("the built in cleaners.toml must parse");
    let mut out = defs.cleaner;
    for c in &defs.chromium {
        out.extend(chromium_cleaners(c));
    }
    out
}

fn expand(pattern: &str, home: &Path) -> Option<String> {
    let rest = pattern.strip_prefix("~/")?;
    let home = glob::Pattern::escape(home.to_str()?);
    Some(format!("{home}/{rest}"))
}

/// Paths a target matches, relative to the home folder.
fn matches(target: &Target, home: &Path) -> Vec<PathBuf> {
    let Some(pattern) = expand(&target.path, home) else { return Vec::new() };
    let excludes: Vec<PathBuf> = target
        .exclude
        .iter()
        .filter_map(|e| e.strip_prefix("~/").map(|r| home.join(r)))
        .collect();
    let Ok(paths) = glob::glob(&pattern) else { return Vec::new() };
    paths
        .flatten()
        .filter(|p| !excludes.iter().any(|e| p.starts_with(e)))
        .filter_map(|p| p.strip_prefix(home).ok().map(Path::to_path_buf))
        .collect()
}

pub fn exists(def: &CleanerDef, home: &Path) -> bool {
    def.targets.iter().any(|t| !matches(t, home).is_empty())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    Delete,
    Truncate,
    FirefoxHistory,
}

#[derive(Debug, Clone)]
pub struct HomeOp {
    pub rel: PathBuf,
    pub kind: OpKind,
    pub size: u64,
}

pub fn plan(def: &CleanerDef, root: &Root) -> Vec<HomeOp> {
    let home = root.path();
    let mut ops = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |ops: &mut Vec<HomeOp>, op: HomeOp| {
        if seen.insert(op.rel.clone()) {
            ops.push(op);
        }
    };
    for target in &def.targets {
        for rel in matches(target, home) {
            match target.mode {
                Mode::Contents => {
                    let Ok(entries) = root.list(&rel) else { continue };
                    for (name, _) in entries {
                        let child = rel.join(name);
                        let size = root.usage(&child).map(|(s, _)| s).unwrap_or(0);
                        push(&mut ops, HomeOp { rel: child, kind: OpKind::Delete, size });
                    }
                }
                Mode::Delete => {
                    let size = root.usage(&rel).map(|(s, _)| s).unwrap_or(0);
                    push(&mut ops, HomeOp { rel, kind: OpKind::Delete, size });
                }
                Mode::Truncate => {
                    if let Ok(st) = root.stat(&rel) {
                        if file_type(&st) == FileType::RegularFile && st.st_size > 0 {
                            push(&mut ops, HomeOp { rel, kind: OpKind::Truncate, size: disk_size(&st) });
                        }
                    }
                }
                Mode::FirefoxHistory => {
                    if let Ok(st) = root.stat(&rel) {
                        if file_type(&st) == FileType::RegularFile {
                            push(&mut ops, HomeOp { rel, kind: OpKind::FirefoxHistory, size: disk_size(&st) });
                        }
                    }
                }
            }
        }
    }
    ops
}

pub fn describe(op: &HomeOp) -> String {
    let path = format!("~/{}", op.rel.display());
    let size = linuxcleaner_core::util::format_size(op.size);
    match op.kind {
        OpKind::Delete => format!("Delete {path} ({size})"),
        OpKind::Truncate => format!("Empty {path} ({size})"),
        OpKind::FirefoxHistory => format!("Remove history from {path}"),
    }
}

/// Names of running processes, from /proc/*/comm.
pub fn running_processes() -> HashSet<String> {
    let mut out = HashSet::new();
    let Ok(dir) = std::fs::read_dir("/proc") else { return out };
    for entry in dir.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Ok(comm) = std::fs::read_to_string(entry.path().join("comm")) {
            out.insert(comm.trim().to_string());
        }
    }
    out
}

pub fn clean(def: &CleanerDef, root: &Root, running: &HashSet<String>) -> Report {
    let mut report = Report::default();
    if def.running.iter().any(|p| running.contains(p)) {
        report.errors.push(format!("{}: skipped, close the app first", def.name));
        return report;
    }
    for op in plan(def, root) {
        match op.kind {
            OpKind::Delete => report.merge(root.remove(&op.rel)),
            OpKind::Truncate => report.merge(root.truncate(&op.rel)),
            OpKind::FirefoxHistory => match crate::firefox::clear_history(&root.full(&op.rel)) {
                Ok(freed) => {
                    report.freed += freed;
                    report.removed += 1;
                }
                Err(e) => report.errors.push(format!("~/{}: {e}", op.rel.display())),
            },
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definitions_parse() {
        let defs = load();
        assert!(defs.iter().any(|d| d.id == "thumbnails"));
        assert!(defs.iter().any(|d| d.id == "chrome-history"));
        let mut ids = HashSet::new();
        for d in &defs {
            assert!(ids.insert(d.id.clone()), "duplicate id {}", d.id);
            for t in &d.targets {
                assert!(t.path.starts_with("~/"), "{} target {} must be under ~/", d.id, t.path);
                assert!(!t.path.contains(".."), "{} target {}", d.id, t.path);
            }
        }
    }

    #[test]
    fn plans_inside_home_only() {
        let base = std::env::temp_dir().join(format!("lc-home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join(".cache/thumbnails/normal")).unwrap();
        std::fs::write(base.join(".cache/thumbnails/normal/a.png"), vec![1u8; 5000]).unwrap();
        std::fs::write(base.join(".bash_history"), b"ls\n").unwrap();
        let outside = std::env::temp_dir().join(format!("lc-outside-{}", std::process::id()));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep"), b"x").unwrap();
        std::os::unix::fs::symlink(&outside, base.join(".cache/thumbnails/large")).unwrap();

        let root = Root::open(&base).unwrap();
        let defs = load();
        let thumbs = defs.iter().find(|d| d.id == "thumbnails").unwrap();
        let r = clean(thumbs, &root, &HashSet::new());
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert!(outside.join("keep").exists());
        assert!(base.join(".cache/thumbnails").exists());
        assert!(!base.join(".cache/thumbnails/normal").exists());

        let hist = defs.iter().find(|d| d.id == "shell-history").unwrap();
        clean(hist, &root, &HashSet::new());
        assert_eq!(std::fs::read(base.join(".bash_history")).unwrap(), b"");

        std::fs::remove_dir_all(&base).unwrap();
        std::fs::remove_dir_all(&outside).unwrap();
    }
}
