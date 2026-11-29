<p align="center">
  <img src="data/icons/io.github.jegly.LinuxCleaner.svg" width="128" alt="LinuxCleaner icon">
</p>

# LinuxCleaner

Deletes logs, caches and privacy traces on Ubuntu. Rust, GTK4 and libadwaita.

BleachBit and Stacer haven't kept up, so this is a small replacement that does the job and nothing else.

## What it cleans

- System logs in `/var/log`: syslog, auth.log, kern.log, wtmp/btmp/lastlog, apt and dpkg, Xorg, ufw, CUPS, installer, and anything else that looks like a log
- The systemd journal
- Crash reports and core dumps
- Downloaded packages, old snap revisions, `/tmp` and `/var/tmp`
- Firefox, Chrome, Chromium, Brave, Edge and Vivaldi: cache, history, cookies, open tabs, form history (Firefox history is removed from `places.sqlite` so bookmarks stay)
- Thumbnails, recent files, trash, shell history, file manager metadata, app usage history
- Snap and Flatpak app caches, VS Code, Discord, Slack, Spotify, Steam, shader caches, developer caches
- Leftover folders from apps that are no longer installed

It also has switches for GNOME privacy settings and can set a size or age limit for the journal.

## Security

- No network access. The GUI and the root helper both run under a seccomp filter that only allows Unix sockets and blocks io_uring. This is enforced by the kernel, not just by not calling the network.
- The GUI never runs as root. It refuses to start as root.
- Root work goes through `/usr/libexec/linuxcleaner/linuxcleaner-helper`, started with pkexec. It takes no arguments, must be started by pkexec, reads at most 64 KB of JSON and only knows three requests: clean a fixed list of actions, set journal limits, remove journal limits. The app never sends it paths or commands.
- The helper runs only `journalctl`, `apt-get`, `snap` and `systemctl`, by absolute path with an empty environment.
- Every delete and truncate walks the path one folder at a time with `O_NOFOLLOW` and acts relative to the parent folder's file descriptor, so swapping in a symlink can't redirect it. It doesn't cross into other mounted filesystems and refuses to empty a file with more than one hard link.
- Each helper run writes one line to the system log saying who ran it and what was cleaned.
- No timers, no background service, nothing runs unless you click Clean.

Because the GUI has `no_new_privs` set it can't run pkexec itself. At launch the app forks: a small parent process without the filter stays around only to start `pkexec linuxcleaner-helper` when the GUI asks, and passes the request through without reading it.

## Build

Needs Rust, `libgtk-4-dev` and `libadwaita-1-dev`.

```sh
./packaging/build-deb.sh
sudo apt install ./dist/linuxcleaner_0.1.0_amd64.deb
```

## License

GPL-3.0-or-later
