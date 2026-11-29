//! Finds folders left behind by apps that are no longer installed.
//!
//! Snap and Flatpak folders are exact: ~/snap/NAME belongs to snap NAME and
//! ~/.var/app/ID to Flatpak ID. Folders in ~/.config, ~/.local/share and
//! ~/.local/state are a guess, matched against installed packages,
//! programs and desktop files. Nothing here is ticked by default.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

pub struct Leftover {
    /// Relative to the home folder.
    pub rel: PathBuf,
    pub exact: bool,
}

/// Folder names that belong to the desktop itself, not to an app.
const DESKTOP_NAMES: &[&str] = &[
    "autostart", "dconf", "gtk-2.0", "gtk-3.0", "gtk-4.0", "pulse", "pipewire", "wireplumber",
    "systemd", "ibus", "fontconfig", "fonts", "enchant", "evolution", "goa-1.0", "menus", "nautilus",
    "gvfs-metadata", "keyrings", "Trash", "applications", "icons", "mime", "themes", "sounds",
    "backgrounds", "flatpak", "snap", "tracker3", "localsearch", "session", "gnome-session",
    "gnome-shell", "gnome-settings-daemon", "gnome-control-center", "gnome-online-accounts",
    "xdg-desktop-portal", "ubuntu-advantage", "update-notifier", "yelp", "linuxcleaner", "xorg",
    "recently-used.xbel", "user-dirs.dirs", "user-dirs.locale", "mimeapps.list", "Trolltech.conf",
    "QtProject", "kdeglobals", "evince", "eog", "totem", "gedit", "gnome-text-editor", "baobab",
    "org.gnome.Ptyxis", "ptyxis", "gnome-terminal", "nano", "vim", "nvim", "zsh", "bash", "fish",
    "git", "gh", "ssh", "gnupg", "pki", "nss", "containers", "docker", "libvirt", "virt-manager",
    "dbus-1", "speech-dispatcher", "orca", "at-spi2", "bluetooth", "cups", "colord", "geoclue",
    "gstreamer-1.0", "mesa_shader_cache", "mozilla", "go", "pip", "pypoetry", "cargo", "rustup",
    "npm", "node", "yarn", "uv", "recently-used", "vulkan", "glib-2.0", "gsettings", "gnome",
    "tracker", "webkitgtk", "gnome-boxes", "gnome-builder", "lazygit", "htop", "btop", "neofetch",
    "fastfetch", "kitty", "alacritty", "wezterm", "starship", "direnv", "configstore", "Electron",
];

fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase()
}

fn add(known: &mut HashSet<String>, s: &str) {
    let n = norm(s);
    if n.len() >= 2 {
        known.insert(n);
    }
}

fn dir_names(path: &Path) -> Vec<String> {
    fs::read_dir(path)
        .map(|d| d.flatten().filter_map(|e| e.file_name().into_string().ok()).collect())
        .unwrap_or_default()
}

fn installed_snaps() -> HashSet<String> {
    dir_names(Path::new("/snap")).into_iter().filter(|n| n != "bin" && n != "README").collect()
}

fn installed_flatpaks(home: &Path) -> HashSet<String> {
    let mut out: HashSet<String> = dir_names(Path::new("/var/lib/flatpak/app")).into_iter().collect();
    out.extend(dir_names(&home.join(".local/share/flatpak/app")));
    out
}

fn dpkg_packages(known: &mut HashSet<String>) {
    let Ok(text) = fs::read_to_string("/var/lib/dpkg/status") else { return };
    for block in text.split("\n\n") {
        let mut name = None;
        let mut installed = false;
        for line in block.lines() {
            if let Some(v) = line.strip_prefix("Package: ") {
                name = Some(v.trim());
            } else if let Some(v) = line.strip_prefix("Status: ") {
                installed = v.trim().ends_with(" installed");
            }
        }
        if let (Some(n), true) = (name, installed) {
            add(known, n);
        }
    }
}

fn desktop_entries(known: &mut HashSet<String>, home: &Path) {
    let dirs = [
        PathBuf::from("/usr/share/applications"),
        PathBuf::from("/usr/local/share/applications"),
        PathBuf::from("/var/lib/snapd/desktop/applications"),
        PathBuf::from("/var/lib/flatpak/exports/share/applications"),
        home.join(".local/share/applications"),
        home.join(".local/share/flatpak/exports/share/applications"),
    ];
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(stem) = name.strip_suffix(".desktop") else { continue };
            add(known, stem);
            if let Some(last) = stem.rsplit('.').next() {
                add(known, last);
            }
            let Ok(text) = fs::read_to_string(e.path()) else { continue };
            for line in text.lines() {
                if let Some(v) = line.strip_prefix("StartupWMClass=") {
                    add(known, v.trim());
                } else if let Some(v) = line.strip_prefix("Exec=") {
                    if let Some(cmd) = v.split_whitespace().next() {
                        add(known, cmd.rsplit('/').next().unwrap_or(cmd));
                    }
                } else if let Some(v) = line.strip_prefix("Name=") {
                    add(known, v.trim());
                }
            }
        }
    }
}

fn programs(known: &mut HashSet<String>, home: &Path) {
    let mut dirs: Vec<PathBuf> = ["/usr/bin", "/usr/sbin", "/usr/local/bin", "/usr/games", "/snap/bin", "/opt"]
        .iter()
        .map(PathBuf::from)
        .collect();
    dirs.push(home.join(".local/bin"));
    dirs.push(home.join(".cargo/bin"));
    for dir in dirs {
        for name in dir_names(&dir) {
            add(known, &name);
        }
    }
}

fn looks_installed(name: &str, known: &HashSet<String>) -> bool {
    let n = norm(name);
    if n.len() < 3 || known.contains(&n) {
        return true;
    }
    known.iter().any(|k| k.len() >= 4 && n.len() >= 4 && (n.starts_with(k.as_str()) || k.starts_with(n.as_str())))
}

pub fn find(home: &Path) -> Vec<Leftover> {
    let mut out = Vec::new();

    let snaps = installed_snaps();
    if !snaps.is_empty() {
        for name in dir_names(&home.join("snap")) {
            if !snaps.contains(&name) && home.join("snap").join(&name).is_dir() {
                out.push(Leftover { rel: PathBuf::from("snap").join(name), exact: true });
            }
        }
    }

    let flatpaks = installed_flatpaks(home);
    for id in dir_names(&home.join(".var/app")) {
        if !flatpaks.contains(&id) {
            out.push(Leftover { rel: PathBuf::from(".var/app").join(id), exact: true });
        }
    }

    let mut known = HashSet::new();
    dpkg_packages(&mut known);
    desktop_entries(&mut known, home);
    programs(&mut known, home);
    for s in &snaps {
        add(&mut known, s);
    }
    for f in &flatpaks {
        add(&mut known, f);
        if let Some(last) = f.rsplit('.').next() {
            add(&mut known, last);
        }
    }
    let desktop: HashSet<&str> = DESKTOP_NAMES.iter().copied().collect();

    for base in [".config", ".local/share", ".local/state"] {
        for name in dir_names(&home.join(base)) {
            if desktop.contains(name.as_str()) || name.starts_with('.') {
                continue;
            }
            let path = home.join(base).join(&name);
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            if !meta.is_dir() || looks_installed(&name, &known) {
                continue;
            }
            out.push(Leftover { rel: PathBuf::from(base).join(name), exact: false });
        }
    }
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching() {
        let mut known = HashSet::new();
        for k in ["google-chrome", "code", "obs-studio", "vlc"] {
            add(&mut known, k);
        }
        assert!(looks_installed("google-chrome", &known));
        assert!(looks_installed("Code", &known));
        assert!(looks_installed("obs-studio", &known));
        assert!(!looks_installed("Signal", &known));
        assert!(!looks_installed("spotify", &known));
    }
}
