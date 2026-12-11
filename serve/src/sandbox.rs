//! Confines the rustc that compiles a module (from nostr-relay's relayd): Landlock keeps it to
//! the toolchain, the SDK and its own work directory with no network, rlimits bound its cpu
//! time and output, and it can't gain privileges. A module's source can read files at compile
//! time (`include_str!`), so without this one written by a model (or anyone a server compiles
//! for) could read the server's keys.
//!
//! Everything that allocates happens before the fork: the child only makes raw syscalls.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

// uapi/linux/landlock.h, which libc doesn't carry
#[repr(C)]
struct RulesetAttr {
    handled_access_fs: u64,
    handled_access_net: u64,
    scoped: u64,
}

#[repr(C, packed)]
struct PathBeneathAttr {
    allowed_access: u64,
    parent_fd: i32,
}

const CREATE_RULESET_VERSION: u32 = 1 << 0;
const RULE_PATH_BENEATH: u32 = 1;

const FS_EXECUTE: u64 = 1 << 0;
const FS_WRITE_FILE: u64 = 1 << 1;
const FS_READ_FILE: u64 = 1 << 2;
const FS_READ_DIR: u64 = 1 << 3;
/// every right up to MAKE_SYM, the ones ABI 1 knows
const FS_ABI1: u64 = (1 << 13) - 1;
const FS_REFER: u64 = 1 << 13;
const FS_TRUNCATE: u64 = 1 << 14;
const FS_IOCTL_DEV: u64 = 1 << 15;
/// the rights that apply to a file rather than a directory
const FS_FILE: u64 = FS_EXECUTE | FS_WRITE_FILE | FS_READ_FILE | FS_TRUNCATE | FS_IOCTL_DEV;

const NET_BIND_TCP: u64 = 1 << 0;
const NET_CONNECT_TCP: u64 = 1 << 1;

const SCOPE_ABSTRACT_UNIX_SOCKET: u64 = 1 << 0;
const SCOPE_SIGNAL: u64 = 1 << 1;

/// TCP rules arrived in ABI 4 (linux 6.7). below that the compiler could reach the network
const MIN_ABI: i64 = 4;

const CPU_SECONDS: u64 = 120;
const MAX_FILE: u64 = 256 * 1024 * 1024;
const MAX_MEMORY: u64 = 4 * 1024 * 1024 * 1024;

/// what the system's dynamic loader needs to start rustc
const SYSTEM_LIBS: &[&str] = &[
    "/usr/lib",
    "/usr/lib64",
    "/lib",
    "/lib64",
    "/etc/ld.so.cache",
];

pub struct Sandbox {
    ruleset: OwnedFd,
}

impl Sandbox {
    /// a sandbox that may read (and execute) under `read` and do anything under `write`
    pub fn new(read: &[&Path], write: &Path) -> io::Result<Self> {
        // SAFETY: asking for the ABI version takes no pointers
        let abi = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                std::ptr::null::<RulesetAttr>(),
                0usize,
                CREATE_RULESET_VERSION,
            )
        };
        if abi < MIN_ABI {
            return Err(io::Error::other(format!(
                "compiling modules needs Landlock ABI {MIN_ABI} (linux 6.7) or newer, this kernel has {}",
                if abi < 0 {
                    "none".to_string()
                } else {
                    abi.to_string()
                }
            )));
        }

        let mut fs = FS_ABI1 | FS_REFER | FS_TRUNCATE;
        if abi >= 5 {
            fs |= FS_IOCTL_DEV;
        }
        let attr = RulesetAttr {
            handled_access_fs: fs,
            // handled with no rules: no TCP at all
            handled_access_net: NET_BIND_TCP | NET_CONNECT_TCP,
            scoped: if abi >= 6 {
                SCOPE_ABSTRACT_UNIX_SOCKET | SCOPE_SIGNAL
            } else {
                0
            },
        };
        // SAFETY: attr outlives the call and its size is passed along
        let fd = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &attr as *const RulesetAttr,
                size_of::<RulesetAttr>(),
                0u32,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the kernel just handed us this fd
        let sandbox = Sandbox {
            ruleset: unsafe { OwnedFd::from_raw_fd(fd as i32) },
        };

        let system: Vec<&Path> = SYSTEM_LIBS.iter().map(Path::new).collect();
        for path in read.iter().chain(&system) {
            sandbox.allow(path, FS_EXECUTE | FS_READ_FILE | FS_READ_DIR)?;
        }
        sandbox.allow(write, fs)?;
        Ok(sandbox)
    }

    fn allow(&self, path: &Path, access: u64) -> io::Result<()> {
        let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
            return Err(io::Error::other("path with a nul byte"));
        };
        // SAFETY: c is a valid C string
        let fd = unsafe { libc::open(c.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
        if fd < 0 {
            let err = io::Error::last_os_error();
            // a system path this distribution doesn't have
            return if err.kind() == io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(err)
            };
        }
        // SAFETY: open just returned it
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };

        let access = if path.is_dir() {
            access
        } else {
            access & FS_FILE
        };
        let rule = PathBeneathAttr {
            allowed_access: access,
            parent_fd: fd.as_raw_fd(),
        };
        // SAFETY: rule outlives the call
        let ret = unsafe {
            libc::syscall(
                libc::SYS_landlock_add_rule,
                self.ruleset.as_raw_fd(),
                RULE_PATH_BENEATH,
                &rule as *const PathBeneathAttr,
                0u32,
            )
        };
        if ret < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// confine `cmd` once it forks. the ruleset fd must stay open until it is spawned
    pub fn apply(&self, cmd: &mut Command) {
        let ruleset = self.ruleset.as_raw_fd();
        let limit = |resource, value| {
            let rlim = libc::rlimit {
                rlim_cur: value,
                rlim_max: value,
            };
            // SAFETY: setrlimit is async-signal-safe and rlim is on this stack
            if unsafe { libc::setrlimit(resource, &rlim) } < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        };

        // SAFETY: only async-signal-safe syscalls run between fork and exec
        unsafe {
            cmd.pre_exec(move || {
                limit(libc::RLIMIT_CPU, CPU_SECONDS)?;
                limit(libc::RLIMIT_FSIZE, MAX_FILE)?;
                limit(libc::RLIMIT_AS, MAX_MEMORY)?;
                limit(libc::RLIMIT_CORE, 0)?;
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::syscall(libc::SYS_landlock_restrict_self, ruleset, 0u32) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
}
