//! Takes away network access from the current process and everything it
//! starts, using a seccomp filter.
//!
//! socket() is only allowed for AF_UNIX, which GTK needs for Wayland, X11
//! and D-Bus. io_uring is blocked too, because it can create sockets
//! without going through the socket() syscall. Syscalls from other
//! architectures (32-bit compat, x32) are refused outright, since their
//! numbers differ and would slip past the checks.
//!
//! The filter can't be removed once installed. It sets no_new_privs, so
//! setuid programs like pkexec stop working afterwards. The app installs
//! it in its GUI process and keeps a small unfiltered parent around that
//! only starts the helper.

use std::io;

const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;
const SECCOMP_RET_KILL_PROCESS: u32 = 0x8000_0000;

const BPF_LD_W_ABS: u16 = 0x00 | 0x00 | 0x20; // BPF_LD | BPF_W | BPF_ABS
const BPF_JEQ_K: u16 = 0x05 | 0x10 | 0x00; // BPF_JMP | BPF_JEQ | BPF_K
const BPF_JGE_K: u16 = 0x05 | 0x30 | 0x00; // BPF_JMP | BPF_JGE | BPF_K
const BPF_RET_K: u16 = 0x06 | 0x00; // BPF_RET | BPF_K

// Offsets into struct seccomp_data.
const OFF_NR: u32 = 0;
const OFF_ARCH: u32 = 4;
const OFF_ARG0_LO: u32 = 16;

const AF_UNIX: u32 = 1;
const EPERM: u32 = 1;

#[cfg(target_arch = "x86_64")]
mod arch {
    pub const AUDIT_ARCH: u32 = 0xc000_003e;
    pub const SYS_SOCKET: u32 = 41;
    // x32 syscalls have this bit set. Refuse all of them.
    pub const X32_BIT: u32 = 0x4000_0000;
}

#[cfg(target_arch = "aarch64")]
mod arch {
    pub const AUDIT_ARCH: u32 = 0xc000_00b7;
    pub const SYS_SOCKET: u32 = 198;
    pub const X32_BIT: u32 = u32::MAX;
}

const SYS_IO_URING_SETUP: u32 = 425;
const SYS_IO_URING_ENTER: u32 = 426;
const SYS_IO_URING_REGISTER: u32 = 427;

fn stmt(code: u16, k: u32) -> libc::sock_filter {
    libc::sock_filter { code, jt: 0, jf: 0, k }
}

fn jump(code: u16, k: u32, jt: u8, jf: u8) -> libc::sock_filter {
    libc::sock_filter { code, jt, jf, k }
}

fn program() -> Vec<libc::sock_filter> {
    let deny = SECCOMP_RET_ERRNO | EPERM;
    vec![
        // 0: wrong architecture, kill
        stmt(BPF_LD_W_ABS, OFF_ARCH),
        jump(BPF_JEQ_K, arch::AUDIT_ARCH, 1, 0),
        stmt(BPF_RET_K, SECCOMP_RET_KILL_PROCESS),
        // 3: load syscall number
        stmt(BPF_LD_W_ABS, OFF_NR),
        // 4: x32 syscalls on x86_64
        jump(BPF_JGE_K, arch::X32_BIT, 8, 0),
        // 5..7: io_uring
        jump(BPF_JEQ_K, SYS_IO_URING_SETUP, 7, 0),
        jump(BPF_JEQ_K, SYS_IO_URING_ENTER, 6, 0),
        jump(BPF_JEQ_K, SYS_IO_URING_REGISTER, 5, 0),
        // 8: socket
        jump(BPF_JEQ_K, arch::SYS_SOCKET, 1, 0),
        // 9: anything else is allowed
        stmt(BPF_RET_K, SECCOMP_RET_ALLOW),
        // 10: socket(domain, ...): only AF_UNIX
        stmt(BPF_LD_W_ABS, OFF_ARG0_LO),
        jump(BPF_JEQ_K, AF_UNIX, 0, 1),
        stmt(BPF_RET_K, SECCOMP_RET_ALLOW),
        // 13: refused
        stmt(BPF_RET_K, deny),
    ]
}

/// Installs the filter for this thread and every thread and process it
/// creates afterwards. Call it before starting any threads.
pub fn install() -> io::Result<()> {
    let filter = program();
    let prog = libc::sock_fprog { len: filter.len() as u16, filter: filter.as_ptr() as *mut _ };
    unsafe {
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
            return Err(io::Error::last_os_error());
        }
        if libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &prog as *const _) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jump_targets() {
        let p = program();
        let deny = SECCOMP_RET_ERRNO | EPERM;
        let target = |pc: usize| pc + 1 + p[pc].jt as usize;
        // x32 and io_uring land on the deny return.
        for pc in 4..=7 {
            assert_eq!(p[target(pc)].code, BPF_RET_K, "pc {pc}");
            assert_eq!(p[target(pc)].k, deny, "pc {pc}");
        }
        // socket goes to the family check.
        assert_eq!(p[target(8)].k, OFF_ARG0_LO);
        // AF_UNIX allowed, everything else denied.
        assert_eq!(p[12].k, SECCOMP_RET_ALLOW);
        assert_eq!(p[11 + 1 + p[11].jf as usize].k, deny);
        // Wrong arch is killed.
        assert_eq!(p[1 + 1 + p[1].jf as usize].k, SECCOMP_RET_KILL_PROCESS);
    }

    /// Runs in a child process so the filter doesn't affect other tests.
    #[test]
    fn blocks_inet_but_not_unix() {
        unsafe {
            let pid = libc::fork();
            assert!(pid >= 0);
            if pid == 0 {
                let code = (|| {
                    if install().is_err() {
                        return 10;
                    }
                    let inet = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
                    if inet >= 0 {
                        return 11;
                    }
                    let inet6 = libc::socket(libc::AF_INET6, libc::SOCK_DGRAM, 0);
                    if inet6 >= 0 {
                        return 12;
                    }
                    let netlink = libc::socket(libc::AF_NETLINK, libc::SOCK_RAW, 0);
                    if netlink >= 0 {
                        return 13;
                    }
                    let unix = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
                    if unix < 0 {
                        return 14;
                    }
                    let uring = libc::syscall(SYS_IO_URING_SETUP as libc::c_long, 8, std::ptr::null_mut::<u8>());
                    if uring >= 0 {
                        return 15;
                    }
                    0
                })();
                libc::_exit(code);
            }
            let mut status = 0;
            libc::waitpid(pid, &mut status, 0);
            assert!(libc::WIFEXITED(status), "child was killed");
            assert_eq!(libc::WEXITSTATUS(status), 0, "child exit code");
        }
    }
}
