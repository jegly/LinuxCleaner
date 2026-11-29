mod broker;
mod firefox;
mod gnome;
mod home;
mod items;
mod leftovers;
mod limits;
mod ui;

use std::os::unix::net::UnixStream;
use std::process::ExitCode;

pub const APP_ID: &str = "io.github.jegly.LinuxCleaner";

fn main() -> ExitCode {
    if rustix::process::geteuid().is_root() {
        eprintln!("Run LinuxCleaner as your normal user. It asks for your password when it needs root.");
        return ExitCode::FAILURE;
    }

    // Split into a tiny parent that can start pkexec and a GUI child with
    // no network access. See broker.rs.
    let (parent_sock, child_sock) = match UnixStream::pair() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("socketpair: {e}");
            return ExitCode::FAILURE;
        }
    };
    let parent_pid = std::process::id() as libc::pid_t;
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        eprintln!("fork: {}", std::io::Error::last_os_error());
        return ExitCode::FAILURE;
    }

    if pid > 0 {
        drop(child_sock);
        broker::serve(parent_sock);
        let mut status = 0;
        unsafe { libc::waitpid(pid, &mut status, 0) };
        return if libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0 {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }

    drop(parent_sock);
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
        if libc::getppid() != parent_pid {
            libc::_exit(1);
        }
    }
    if let Err(e) = linuxcleaner_core::nonet::install() {
        eprintln!("Could not turn off network access, not starting: {e}");
        return ExitCode::FAILURE;
    }
    let code = ui::run(broker::Client::new(child_sock));
    if code == gtk::glib::ExitCode::SUCCESS {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
