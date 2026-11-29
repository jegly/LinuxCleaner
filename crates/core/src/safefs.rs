//! Filesystem operations that never follow symlinks.
//!
//! Every operation starts from a `Root`, a directory opened one component at
//! a time with `O_NOFOLLOW`. Paths under a root are walked the same way, and
//! the final change (unlink, truncate) is made relative to the parent
//! directory's file descriptor. If anything along the way is a symlink the
//! kernel refuses with ELOOP or ENOTDIR and we skip it.
//!
//! This matters most in the root helper, which cleans directories like
//! /tmp and /var/log where other users or service accounts can create
//! files. A plain `std::fs::remove_dir_all` there can be tricked into
//! deleting files outside the target by swapping a directory for a link.

use rustix::fs::{
    fstat, ftruncate, openat, statat, unlinkat, AtFlags, Dir, FileType, Mode, OFlags, Stat, CWD,
};
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use crate::util::explain;

const MAX_DEPTH: usize = 128;

fn dir_flags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

/// Bytes a file really uses on disk. Sparse files like lastlog report a
/// huge apparent size, so we count allocated blocks instead.
pub fn disk_size(st: &Stat) -> u64 {
    (st.st_blocks as u64).saturating_mul(512)
}

pub fn file_type(st: &Stat) -> FileType {
    FileType::from_raw_mode(st.st_mode as _)
}

/// Result of a cleaning operation. Errors are collected instead of stopping
/// at the first one, so one locked file doesn't block the rest.
#[derive(Debug, Default, Clone)]
pub struct Report {
    pub freed: u64,
    pub removed: u32,
    pub errors: Vec<String>,
}

impl Report {
    pub fn merge(&mut self, other: Report) {
        self.freed += other.freed;
        self.removed += other.removed;
        self.errors.extend(other.errors);
    }
}

/// Splits a relative path into plain components, rejecting anything that
/// could climb out of the root (`..`, absolute paths, `.`).
fn components(rel: &Path) -> io::Result<Vec<&OsStr>> {
    let mut out = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(s) => out.push(s),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "path must be relative and must not contain . or ..",
                ))
            }
        }
    }
    Ok(out)
}

pub struct Root {
    fd: OwnedFd,
    dev: u64,
    path: PathBuf,
}

impl Root {
    /// Opens an absolute directory path without following symlinks in any
    /// component.
    pub fn open(path: &Path) -> io::Result<Root> {
        if !path.is_absolute() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "root must be absolute"));
        }
        let mut fd = openat(CWD, "/", dir_flags(), Mode::empty())?;
        let rel = path.strip_prefix("/").unwrap_or(path);
        for c in components(rel)? {
            fd = openat(&fd, c, dir_flags(), Mode::empty())?;
        }
        let st = fstat(&fd)?;
        Ok(Root { fd, dev: st.st_dev as u64, path: path.to_path_buf() })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn full(&self, rel: &Path) -> PathBuf {
        self.path.join(rel)
    }

    /// Opens a directory below the root. An empty path returns the root.
    fn open_dir(&self, rel: &Path) -> io::Result<OwnedFd> {
        let mut fd = openat(&self.fd, ".", dir_flags(), Mode::empty())?;
        for c in components(rel)? {
            fd = openat(&fd, c, dir_flags(), Mode::empty())?;
        }
        Ok(fd)
    }

    fn parent_and_name(&self, rel: &Path) -> io::Result<(OwnedFd, OsString)> {
        let parts = components(rel)?;
        let (name, parents) = parts
            .split_last()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "empty path"))?;
        let mut fd = openat(&self.fd, ".", dir_flags(), Mode::empty())?;
        for c in parents {
            fd = openat(&fd, *c, dir_flags(), Mode::empty())?;
        }
        Ok((fd, name.to_os_string()))
    }

    /// lstat of a path below the root.
    pub fn stat(&self, rel: &Path) -> io::Result<Stat> {
        if rel.as_os_str().is_empty() {
            return Ok(fstat(&self.fd)?);
        }
        let (parent, name) = self.parent_and_name(rel)?;
        Ok(statat(&parent, name.as_os_str(), AtFlags::SYMLINK_NOFOLLOW)?)
    }

    /// Lists a directory. Entries come back with their lstat data.
    pub fn list(&self, rel: &Path) -> io::Result<Vec<(OsString, Stat)>> {
        let fd = self.open_dir(rel)?;
        list_fd(&fd)
    }

    /// Disk usage of a file or directory tree. Stays on one filesystem and
    /// doesn't follow links. Unreadable parts are skipped and counted in the
    /// second value.
    pub fn usage(&self, rel: &Path) -> io::Result<(u64, u32)> {
        let st = self.stat(rel)?;
        if file_type(&st) != FileType::Directory {
            return Ok((disk_size(&st), 0));
        }
        let fd = self.open_dir(rel)?;
        let mut denied = 0;
        let total = disk_size(&st) + usage_fd(&fd, self.dev, 0, &mut denied);
        Ok((total, denied))
    }

    /// Walks a tree and calls `f` with each entry's path (relative to the
    /// root) and lstat data. Directories are visited before their contents.
    /// Returns how many directories couldn't be read.
    pub fn walk(&self, rel: &Path, max_depth: usize, f: &mut dyn FnMut(&Path, &Stat)) -> u32 {
        let fd = match self.open_dir(rel) {
            Ok(fd) => fd,
            Err(_) => return 1,
        };
        let mut denied = 0;
        walk_fd(&fd, self.dev, rel, 0, max_depth.min(MAX_DEPTH), f, &mut denied);
        denied
    }

    /// Removes a file, or a directory and everything in it.
    pub fn remove(&self, rel: &Path) -> Report {
        let mut report = Report::default();
        let (parent, name) = match self.parent_and_name(rel) {
            Ok(v) => v,
            Err(e) => {
                report.errors.push(explain(&e, &self.full(rel)));
                return report;
            }
        };
        remove_entry(&parent, &name, self.dev, &self.full(rel), 0, &mut report);
        report
    }

    /// Removes everything inside a directory but keeps the directory.
    pub fn remove_contents(&self, rel: &Path) -> Report {
        let mut report = Report::default();
        let full = self.full(rel);
        match self.open_dir(rel) {
            Ok(fd) => remove_children(&fd, self.dev, &full, 0, &mut report),
            Err(e) if e.raw_os_error() == Some(2) => {}
            Err(e) => report.errors.push(explain(&e, &full)),
        }
        report
    }

    /// Empties a regular file in place, keeping its owner and permissions.
    ///
    /// Refuses files with more than one hard link. Without that check a
    /// service account able to write to /var/log could hard link something
    /// like /etc/shadow into it and get root to truncate it.
    pub fn truncate(&self, rel: &Path) -> Report {
        let mut report = Report::default();
        let full = self.full(rel);
        let result = (|| -> io::Result<u64> {
            let (parent, name) = self.parent_and_name(rel)?;
            let fd = openat(
                &parent,
                name.as_os_str(),
                OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC,
                Mode::empty(),
            )?;
            let st = fstat(&fd)?;
            if file_type(&st) != FileType::RegularFile {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
            }
            if st.st_nlink > 1 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "has more than one hard link, refusing to truncate",
                ));
            }
            let size = disk_size(&st);
            ftruncate(&fd, 0)?;
            Ok(size)
        })();
        match result {
            Ok(size) => {
                report.freed += size;
                report.removed += 1;
            }
            Err(e) if e.raw_os_error() == Some(2) => {}
            Err(e) => report.errors.push(explain(&e, &full)),
        }
        report
    }
}

fn os(name: &std::ffi::CStr) -> OsString {
    OsStr::from_bytes(name.to_bytes()).to_os_string()
}

fn list_fd(fd: &OwnedFd) -> io::Result<Vec<(OsString, Stat)>> {
    let mut out = Vec::new();
    for entry in Dir::read_from(fd)? {
        let entry = entry?;
        let name = entry.file_name();
        let bytes = name.to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        if let Ok(st) = statat(fd, name, AtFlags::SYMLINK_NOFOLLOW) {
            out.push((os(name), st));
        }
    }
    Ok(out)
}

fn usage_fd(fd: &OwnedFd, dev: u64, depth: usize, denied: &mut u32) -> u64 {
    if depth >= MAX_DEPTH {
        return 0;
    }
    let entries = match list_fd(fd) {
        Ok(e) => e,
        Err(_) => {
            *denied += 1;
            return 0;
        }
    };
    let mut total = 0;
    for (name, st) in entries {
        total += disk_size(&st);
        if file_type(&st) == FileType::Directory && st.st_dev as u64 == dev {
            match openat(fd, name.as_os_str(), dir_flags(), Mode::empty()) {
                Ok(child) => total += usage_fd(&child, dev, depth + 1, denied),
                Err(_) => *denied += 1,
            }
        }
    }
    total
}

fn walk_fd(
    fd: &OwnedFd,
    dev: u64,
    rel: &Path,
    depth: usize,
    max_depth: usize,
    f: &mut dyn FnMut(&Path, &Stat),
    denied: &mut u32,
) {
    let entries = match list_fd(fd) {
        Ok(e) => e,
        Err(_) => {
            *denied += 1;
            return;
        }
    };
    for (name, st) in entries {
        let child_rel = rel.join(&name);
        f(&child_rel, &st);
        if file_type(&st) == FileType::Directory && st.st_dev as u64 == dev && depth + 1 < max_depth {
            match openat(fd, name.as_os_str(), dir_flags(), Mode::empty()) {
                Ok(child) => walk_fd(&child, dev, &child_rel, depth + 1, max_depth, f, denied),
                Err(_) => *denied += 1,
            }
        }
    }
}

fn remove_entry(parent: &OwnedFd, name: &OsStr, dev: u64, full: &Path, depth: usize, report: &mut Report) {
    let st = match statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(st) => st,
        Err(e) => {
            let e: io::Error = e.into();
            if e.raw_os_error() != Some(2) {
                report.errors.push(explain(&e, full));
            }
            return;
        }
    };
    if file_type(&st) == FileType::Directory {
        if st.st_dev as u64 != dev {
            report.errors.push(format!("{}: skipped, it is a different filesystem", full.display()));
            return;
        }
        if depth >= MAX_DEPTH {
            report.errors.push(format!("{}: skipped, folders nested too deep", full.display()));
            return;
        }
        match openat(parent, name, dir_flags(), Mode::empty()) {
            Ok(child) => remove_children(&child, dev, full, depth + 1, report),
            Err(e) => {
                report.errors.push(explain(&e.into(), full));
                return;
            }
        }
        match unlinkat(parent, name, AtFlags::REMOVEDIR) {
            Ok(()) => report.removed += 1,
            // Not empty means something inside couldn't be removed, which
            // is already in the error list.
            Err(e) if e.raw_os_error() == 39 => {}
            Err(e) => report.errors.push(explain(&e.into(), full)),
        }
        report.freed += disk_size(&st);
    } else {
        match unlinkat(parent, name, AtFlags::empty()) {
            Ok(()) => {
                // Only count the space if this was the last link.
                if st.st_nlink <= 1 {
                    report.freed += disk_size(&st);
                }
                report.removed += 1;
            }
            Err(e) if e.raw_os_error() == 2 => {}
            Err(e) => report.errors.push(explain(&e.into(), full)),
        }
    }
}

fn remove_children(fd: &OwnedFd, dev: u64, full: &Path, depth: usize, report: &mut Report) {
    // Read all names first. Unlinking while iterating a directory stream
    // can make readdir skip or repeat entries.
    let names: Vec<OsString> = match list_fd(fd) {
        Ok(entries) => entries.into_iter().map(|(n, _)| n).collect(),
        Err(e) => {
            report.errors.push(explain(&e, full));
            return;
        }
    };
    for name in names {
        remove_entry(fd, &name, dev, &full.join(&name), depth, report);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    fn tmpdir(tag: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("lc-test-{}-{}", tag, std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        base
    }

    #[test]
    fn rejects_parent_components() {
        let dir = tmpdir("parent");
        let root = Root::open(&dir).unwrap();
        let r = root.remove(Path::new("../x"));
        assert_eq!(r.removed, 0);
        assert!(!r.errors.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn does_not_follow_symlinked_dir() {
        let dir = tmpdir("symlink");
        let outside = tmpdir("outside");
        fs::write(outside.join("keep.txt"), b"important").unwrap();
        fs::create_dir(dir.join("target")).unwrap();
        symlink(&outside, dir.join("target/link")).unwrap();

        let root = Root::open(&dir).unwrap();
        // Removing through the link must fail.
        let r = root.remove(Path::new("target/link/keep.txt"));
        assert!(!r.errors.is_empty());
        // Removing the tree removes the link itself, not what it points to.
        let r = root.remove_contents(Path::new("target"));
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert!(outside.join("keep.txt").exists());
        assert!(!dir.join("target/link").exists());

        fs::remove_dir_all(dir).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn root_with_symlink_component_fails() {
        let dir = tmpdir("rootlink");
        fs::create_dir(dir.join("real")).unwrap();
        symlink(dir.join("real"), dir.join("alias")).unwrap();
        assert!(Root::open(&dir.join("alias")).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn truncate_refuses_hardlinks_and_symlinks() {
        let dir = tmpdir("trunc");
        fs::write(dir.join("a.log"), b"hello").unwrap();
        fs::hard_link(dir.join("a.log"), dir.join("b.log")).unwrap();
        fs::write(dir.join("c.log"), b"world").unwrap();
        symlink(dir.join("c.log"), dir.join("d.log")).unwrap();

        let root = Root::open(&dir).unwrap();
        assert!(!root.truncate(Path::new("a.log")).errors.is_empty());
        assert!(!root.truncate(Path::new("d.log")).errors.is_empty());
        assert_eq!(fs::read(dir.join("a.log")).unwrap(), b"hello");
        assert_eq!(fs::read(dir.join("c.log")).unwrap(), b"world");

        fs::remove_file(dir.join("b.log")).unwrap();
        let r = root.truncate(Path::new("a.log"));
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(fs::read(dir.join("a.log")).unwrap(), b"");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn removes_nested_tree() {
        let dir = tmpdir("tree");
        fs::create_dir_all(dir.join("a/b/c")).unwrap();
        fs::write(dir.join("a/b/c/f"), vec![0u8; 8192]).unwrap();
        fs::write(dir.join("a/g"), b"x").unwrap();
        let root = Root::open(&dir).unwrap();
        let r = root.remove(Path::new("a"));
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert!(!dir.join("a").exists());
        assert!(r.freed > 0);
        fs::remove_dir_all(dir).unwrap();
    }
}
