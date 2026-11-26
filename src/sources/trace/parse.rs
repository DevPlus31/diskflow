//! Parsing `fs_usage -w -f filesys` output, and resolving file descriptors back to paths.
//!
//! A wide-mode line looks like:
//!
//! ```text
//! 12:01:31.618337  open       F=4   (R_____N____)  /Users/me/src/main.rs   0.000046   rustc.1234567
//! 12:01:31.618401  read       F=4   B=0x2bd1                               0.000012   rustc.1234567
//! 12:01:31.700000  pwrite     F=12  B=0x1000  O=0x0                        0.000031 W Google Chrome.98
//! ```
//!
//! Timestamp, call, then call-specific fields (`F=` descriptor, `B=` byte count in hex,
//! `[errno]`, open flags, path), the elapsed time with six decimals, an optional `W`, and
//! finally `process.thread`. Paths and process names may contain spaces, so fields are located
//! by shape rather than by column.
//!
//! `openat` prints its path as `[dirfd]/path`: `[-2]//abs/path` for an absolute path, or
//! `[8]/rel/path` for a path relative to descriptor 8.

use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
};

/// Upper bound on tracked open files, so descriptors never closed in view cannot leak memory.
const FD_TABLE_CAPACITY: usize = 100_000;
/// `AT_FDCWD` on macOS: an `openat` relative to the working directory, which we cannot see.
const AT_FDCWD: i32 = -2;
/// macOS firmlink prefix. The kernel may report `/Users/x` as `/System/Volumes/Data/Users/x`.
const DATA_VOLUME_PREFIX: &str = "/System/Volumes/Data";

/// Whether bytes moved into or out of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IoOp {
    Read,
    Write,
}

/// What an opened descriptor refers to, as far as the trace line tells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenTarget {
    /// An absolute path.
    Absolute(String),
    /// A path relative to another open descriptor in the same process (`openat`).
    Relative { dirfd: u32, rest: String },
    /// Nothing usable: no path printed, a path relative to the working directory, or a path the
    /// kernel truncated.
    Unknown,
}

impl OpenTarget {
    /// Reads the path column of a successful open.
    fn parse(text: &str) -> Self {
        if let Some((dirfd, rest)) = text
            .strip_prefix('[')
            .and_then(|inner| inner.split_once("]/"))
        {
            return match (dirfd.trim().parse::<i32>(), rest) {
                (Ok(_), rest) if rest.starts_with('/') => Self::Absolute(rest.to_owned()),
                (Ok(AT_FDCWD) | Err(_), _) => Self::Unknown,
                (Ok(dirfd), rest) => {
                    u32::try_from(dirfd).map_or(Self::Unknown, |dirfd| Self::Relative {
                        dirfd,
                        rest: rest.to_owned(),
                    })
                }
            };
        }
        if text.starts_with('/') {
            Self::Absolute(text.to_owned())
        } else {
            Self::Unknown
        }
    }
}

/// The parts of one `fs_usage` line that matter for attributing bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TraceLine {
    /// A file was opened; `fd` now refers to `target` in `process`.
    Open {
        process: String,
        fd: u32,
        target: OpenTarget,
    },
    /// `fd` in `process` was closed.
    Close { process: String, fd: u32 },
    /// `bytes` were read from or written to `fd` in `process`.
    Io {
        process: String,
        fd: u32,
        op: IoOp,
        bytes: u64,
    },
}

/// Which kind of call a line is, for the calls we act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Call {
    Open,
    Close,
    Io(IoOp),
}

fn classify(call: &str) -> Option<Call> {
    match call {
        "close" | "close_nocancel" | "guarded_close_np" => Some(Call::Close),
        "read" | "read_nocancel" | "pread" | "pread_nocancel" | "readv" | "readv_nocancel"
        | "preadv" | "preadv_nocancel" => Some(Call::Io(IoOp::Read)),
        "write" | "write_nocancel" | "pwrite" | "pwrite_nocancel" | "writev"
        | "writev_nocancel" | "pwritev" | "pwritev_nocancel" => Some(Call::Io(IoOp::Write)),
        _ if call.starts_with("open") || call.starts_with("guarded_open") => Some(Call::Open),
        _ => None,
    }
}

/// Parses one line of `fs_usage -w` output. Returns `None` for calls that move no file data,
/// failed calls, and anything unrecognised.
#[must_use]
pub fn parse_line(line: &str) -> Option<TraceLine> {
    let tokens = tokens(line);
    let (_, timestamp) = *tokens.first()?;
    if !is_timestamp(timestamp) {
        return None;
    }
    let call = classify(tokens.get(1)?.1)?;

    // Fields sit between the call and the elapsed time; the process follows the elapsed time.
    let elapsed = 2 + tokens.iter().skip(2).position(|(_, t)| is_elapsed(t))?;
    let after = match tokens.get(elapsed + 1) {
        Some((_, "W")) => elapsed + 2,
        _ => elapsed + 1,
    };
    let (process_start, _) = *tokens.get(after)?;
    let process = strip_thread_id(line[process_start..].trim()).to_owned();

    let fields = &tokens[2..elapsed];
    if fields.iter().any(|(_, t)| is_errno(t)) {
        return None; // The call failed.
    }
    let fd = fields
        .iter()
        .find_map(|(_, t)| t.strip_prefix("F=")?.parse::<u32>().ok())?;

    match call {
        Call::Close => Some(TraceLine::Close { process, fd }),
        Call::Io(op) => {
            let bytes = fields
                .iter()
                .find_map(|(_, t)| u64::from_str_radix(t.strip_prefix("B=0x")?, 16).ok())?;
            Some(TraceLine::Io {
                process,
                fd,
                op,
                bytes,
            })
        }
        Call::Open => {
            // The path runs from its first token to the end of the last field (it may contain
            // spaces). A successful open may print no path at all; that still matters, because
            // it replaces whatever `fd` referred to before.
            let target = match (fields.iter().find(|(_, t)| !is_field(t)), fields.last()) {
                (Some(&(start, _)), Some(&(last_start, last))) => {
                    OpenTarget::parse(line[start..last_start + last.len()].trim())
                }
                _ => OpenTarget::Unknown,
            };
            Some(TraceLine::Open {
                process,
                fd,
                target,
            })
        }
    }
}

/// Splits on whitespace, keeping each token's byte offset so substrings can be recovered.
fn tokens(line: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in line.char_indices() {
        match (c.is_whitespace(), start) {
            (true, Some(s)) => {
                out.push((s, &line[s..i]));
                start = None;
            }
            (false, None) => start = Some(i),
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push((s, &line[s..]));
    }
    out
}

/// `HH:MM:SS` with an optional fraction.
fn is_timestamp(token: &str) -> bool {
    let clock = token.split('.').next().unwrap_or_default();
    clock.len() == 8
        && clock.bytes().enumerate().all(|(i, b)| {
            if i == 2 || i == 5 {
                b == b':'
            } else {
                b.is_ascii_digit()
            }
        })
}

/// The elapsed-time column: digits, a dot, then exactly six digits.
fn is_elapsed(token: &str) -> bool {
    token.split_once('.').is_some_and(|(whole, frac)| {
        !whole.is_empty()
            && whole.bytes().all(|b| b.is_ascii_digit())
            && frac.len() == 6
            && frac.bytes().all(|b| b.is_ascii_digit())
    })
}

/// The start of an errno such as `[ 2]` or `[54]`, but not an `openat` prefix like `[3]/path`.
fn is_errno(token: &str) -> bool {
    token.starts_with('[') && !token.contains("]/")
}

/// Tokens that are call fields rather than part of a path.
fn is_field(token: &str) -> bool {
    const PREFIXES: [&str; 6] = ["F=", "B=", "O=", "D=", "A=", "S="];
    PREFIXES.iter().any(|p| token.starts_with(p))
        || (token.starts_with('(') && token.ends_with(')'))
}

/// `"Google Chrome Helper.98765"` becomes `"Google Chrome Helper"`.
fn strip_thread_id(process: &str) -> &str {
    match process.rsplit_once('.') {
        Some((name, tid)) if !tid.is_empty() && tid.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => process,
    }
}

/// Undoes the macOS firmlink so traced paths match the user's view of the filesystem.
fn normalize(path: &Path) -> PathBuf {
    match path.strip_prefix(DATA_VOLUME_PREFIX) {
        Ok(rest) => Path::new("/").join(rest),
        Err(_) => path.to_path_buf(),
    }
}

/// Joins `rest` onto `base`, resolving `.` and `..` without touching the filesystem.
fn join_lexically(base: &Path, rest: &str) -> PathBuf {
    let mut joined = base.to_path_buf();
    for component in Path::new(rest).components() {
        match component {
            Component::ParentDir => {
                joined.pop();
            }
            Component::Normal(part) => joined.push(part),
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
    joined
}

/// Bytes one process moved to or from one file (or an unknown descriptor).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceIo {
    pub process: String,
    /// `None` when the descriptor was opened before tracing began, or is a pipe or socket.
    pub path: Option<PathBuf>,
    pub op: IoOp,
    pub bytes: u64,
}

/// Remembers which path each open descriptor refers to, per process.
///
/// `fs_usage` names processes but does not give their pids, so same-named processes share one
/// table. Their descriptors can collide, making attribution approximate in that case.
#[derive(Debug, Default)]
pub struct FdTable {
    open: HashMap<(String, u32), PathBuf>,
}

impl FdTable {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Updates the table from one line and returns the resolved I/O, if the line was I/O.
    pub fn apply(&mut self, line: TraceLine) -> Option<TraceIo> {
        match line {
            TraceLine::Open {
                process,
                fd,
                target,
            } => {
                let resolved = match target {
                    OpenTarget::Absolute(path) => Some(normalize(Path::new(&path))),
                    OpenTarget::Relative { dirfd, rest } => self
                        .path_of(&process, dirfd)
                        .map(|base| normalize(&join_lexically(base, &rest))),
                    OpenTarget::Unknown => None,
                };
                let key = (process, fd);
                match resolved {
                    Some(path) => {
                        if self.open.len() >= FD_TABLE_CAPACITY {
                            self.open.clear();
                        }
                        self.open.insert(key, path);
                    }
                    // The descriptor now refers to something we cannot name; forget the old one.
                    None => {
                        self.open.remove(&key);
                    }
                }
                None
            }
            TraceLine::Close { process, fd } => {
                self.open.remove(&(process, fd));
                None
            }
            TraceLine::Io { bytes: 0, .. } => None,
            TraceLine::Io {
                process,
                fd,
                op,
                bytes,
            } => {
                let key = (process, fd);
                let path = self.open.get(&key).cloned();
                let (process, _) = key;
                Some(TraceIo {
                    process,
                    path,
                    op,
                    bytes,
                })
            }
        }
    }

    /// Number of descriptors currently tracked.
    #[must_use]
    pub fn len(&self) -> usize {
        self.open.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.open.is_empty()
    }

    /// The path `fd` refers to in `process`, if known.
    #[must_use]
    pub fn path_of(&self, process: &str, fd: u32) -> Option<&Path> {
        self.open
            .get(&(process.to_owned(), fd))
            .map(PathBuf::as_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Shapes copied from real `fs_usage -w -f filesys` output (macOS 26), paths made generic.
    const OPEN: &str = "23:04:48.327776  open              F=9        (R______________)  /Users/me/project/src/main.rs                                                0.000022   php.178505645";
    const READ: &str = "23:04:48.327778  read              F=9    B=0x14a                                                                                         0.000002   php.178505645";
    const CLOSE: &str = "23:04:48.327786  close             F=9                                                                                                    0.000001   php.178505645";
    const PREAD: &str = "23:04:48.425451  pread             F=8    B=0x1000     O=0x10000000d000                                                                   0.000001   php.178";
    const PWRITE_WAITED: &str = "23:04:48.418209  pwrite            F=6    B=0x1000     O=0x1000003752b8                                                                   0.000008 W Google Chrome Helper (Aperitif).98765";
    const OPEN_SPACES: &str = "23:04:50.723048  guarded_open_dpro F=142      (RWC_____F__X___)  /Users/me/Library/Group Containers/app.shared/Contacts.sqlite-wal          0.000041   WhatsApp.178505069";
    const OPEN_NO_PATH: &str = "23:04:48.407658  open              F=3        (R___________f__)                                                                         0.000014   stty.178505594";
    const OPEN_CWD_RELATIVE: &str = "23:04:48.370527  open              F=9        (R__________X___)  .                                                                      0.000015   php.178505520";
    const OPENAT_ABSOLUTE: &str = "23:04:49.100000  openat            F=16       (R_____N____X___)  [-2]//private/tmp/session/tasks                                        0.000012   2.1.332.178401239";
    const OPENAT_RELATIVE: &str = "23:04:48.407690  openat            F=10       (R______________)  [8]/System/Library/dyld                                                0.000008   stty.178505594";
    const OPEN_FAILED: &str = "23:04:48.408476  open              [  2]      (R______________)  /bin/Info.plist                                                        0.000002   stty.178505594";
    const READ_FAILED: &str = "23:04:50.081315  read              F=75        [ 54]                                                                                     0.000002   node.171929023";
    const DISK_IO: &str = "23:04:48.500000  RdData[AT2]       D=0x0012a3b4  B=0x4000   /dev/disk3s5  /Users/me/x                                               0.000412 W kernel_task.120";
    const STAT: &str = "23:04:48.700500  getattrlist                          /Users/me                                                                                0.000002   Finder.178502133";
    const FCNTL: &str = "23:04:48.700600  fcntl             F=3   <GETPATH>                                                                                       0.000001   php.178505645";

    fn open(process: &str, fd: u32, target: OpenTarget) -> TraceLine {
        TraceLine::Open {
            process: process.to_owned(),
            fd,
            target,
        }
    }

    fn parsed(line: &str) -> TraceLine {
        parse_line(line).unwrap_or_else(|| panic!("did not parse: {line}"))
    }

    #[test]
    fn parses_open_read_close() {
        assert_eq!(
            parsed(OPEN),
            open(
                "php",
                9,
                OpenTarget::Absolute("/Users/me/project/src/main.rs".to_owned())
            )
        );
        assert_eq!(
            parsed(READ),
            TraceLine::Io {
                process: "php".to_owned(),
                fd: 9,
                op: IoOp::Read,
                bytes: 0x14a
            }
        );
        assert_eq!(
            parsed(CLOSE),
            TraceLine::Close {
                process: "php".to_owned(),
                fd: 9
            }
        );
        assert_eq!(
            parsed(PREAD),
            TraceLine::Io {
                process: "php".to_owned(),
                fd: 8,
                op: IoOp::Read,
                bytes: 0x1000
            }
        );
    }

    #[test]
    fn handles_waits_and_process_names_with_spaces_and_dots() {
        assert_eq!(
            parsed(PWRITE_WAITED),
            TraceLine::Io {
                process: "Google Chrome Helper (Aperitif)".to_owned(),
                fd: 6,
                op: IoOp::Write,
                bytes: 0x1000
            }
        );
        let TraceLine::Open { process, .. } = parsed(OPENAT_ABSOLUTE) else {
            panic!("openat did not parse as an open");
        };
        assert_eq!(process, "2.1.332", "a version-named binary keeps its name");
    }

    #[test]
    fn keeps_paths_with_spaces_whole_even_with_a_truncated_call_name() {
        let TraceLine::Open { target, .. } = parsed(OPEN_SPACES) else {
            panic!("guarded_open_dpro did not parse as an open");
        };
        assert_eq!(
            target,
            OpenTarget::Absolute(
                "/Users/me/Library/Group Containers/app.shared/Contacts.sqlite-wal".to_owned()
            )
        );
    }

    #[test]
    fn reads_openat_prefixes() {
        assert_eq!(
            parsed(OPENAT_ABSOLUTE),
            open(
                "2.1.332",
                16,
                OpenTarget::Absolute("/private/tmp/session/tasks".to_owned())
            )
        );
        assert_eq!(
            parsed(OPENAT_RELATIVE),
            open(
                "stty",
                10,
                OpenTarget::Relative {
                    dirfd: 8,
                    rest: "System/Library/dyld".to_owned()
                }
            )
        );
        assert_eq!(
            OpenTarget::parse("[-2]/relative/to/cwd"),
            OpenTarget::Unknown
        );
        assert_eq!(OpenTarget::parse("[x]/what"), OpenTarget::Unknown);
    }

    #[test]
    fn successful_opens_without_a_usable_path_are_still_opens() {
        assert_eq!(parsed(OPEN_NO_PATH), open("stty", 3, OpenTarget::Unknown));
        assert_eq!(
            parsed(OPEN_CWD_RELATIVE),
            open("php", 9, OpenTarget::Unknown)
        );
    }

    #[test]
    fn ignores_failures_and_calls_that_move_no_file_data() {
        for line in [
            OPEN_FAILED,
            READ_FAILED,
            DISK_IO,
            STAT,
            FCNTL,
            "",
            "garbage",
            "12:00 read F=1",
        ] {
            assert_eq!(parse_line(line), None, "{line:?}");
        }
    }

    #[test]
    fn thread_ids_are_stripped_but_dotted_names_survive() {
        assert_eq!(
            strip_thread_id("com.apple.WebKit.Networking.4242"),
            "com.apple.WebKit.Networking"
        );
        assert_eq!(strip_thread_id("2.1.332.178401239"), "2.1.332");
        assert_eq!(strip_thread_id("Finder"), "Finder");
    }

    #[test]
    fn firmlinked_paths_are_normalized() {
        let norm = |p: &str| normalize(Path::new(p));
        assert_eq!(
            norm("/System/Volumes/Data/Users/me/a"),
            PathBuf::from("/Users/me/a")
        );
        assert_eq!(
            norm("/System/Volumes/Datafoo"),
            PathBuf::from("/System/Volumes/Datafoo")
        );
        assert_eq!(norm("/tmp/x"), PathBuf::from("/tmp/x"));
    }

    #[test]
    fn lexical_join_resolves_dot_dot() {
        let base = Path::new("/a/b/c");
        assert_eq!(join_lexically(base, "../../x/./y"), PathBuf::from("/a/x/y"));
        assert_eq!(join_lexically(base, "z"), PathBuf::from("/a/b/c/z"));
    }

    #[test]
    fn descriptors_resolve_to_paths_until_closed() {
        let mut table = FdTable::new();
        assert_eq!(table.apply(parsed(OPEN)), None);
        assert_eq!(
            table.path_of("php", 9),
            Some(Path::new("/Users/me/project/src/main.rs"))
        );

        let io = table.apply(parsed(READ)).expect("read resolves");
        assert_eq!(
            io.path.as_deref(),
            Some(Path::new("/Users/me/project/src/main.rs"))
        );
        assert_eq!((io.op, io.bytes), (IoOp::Read, 0x14a));

        table.apply(parsed(CLOSE));
        assert!(table.is_empty());
        let io = table
            .apply(parsed(READ))
            .expect("read on unknown fd still counts");
        assert_eq!(io.path, None);
    }

    #[test]
    fn openat_resolves_against_its_directory_descriptor() {
        let mut table = FdTable::new();
        table.apply(open(
            "stty",
            8,
            OpenTarget::Absolute("/System/Cryptexes/OS".to_owned()),
        ));
        table.apply(parsed(OPENAT_RELATIVE));
        assert_eq!(
            table.path_of("stty", 10),
            Some(Path::new("/System/Cryptexes/OS/System/Library/dyld"))
        );

        // Relative to a directory we never saw opened: unknown, not guessed.
        table.apply(open(
            "stty",
            11,
            OpenTarget::Relative {
                dirfd: 99,
                rest: "x".to_owned(),
            },
        ));
        assert_eq!(table.path_of("stty", 11), None);
    }

    #[test]
    fn an_open_we_cannot_name_forgets_the_descriptor_s_previous_file() {
        let mut table = FdTable::new();
        table.apply(open(
            "stty",
            3,
            OpenTarget::Absolute("/old/file".to_owned()),
        ));
        // fd 3 is reused without a close we saw; it must not keep pointing at /old/file.
        table.apply(parsed(OPEN_NO_PATH));
        assert_eq!(table.path_of("stty", 3), None);
    }

    #[test]
    fn same_fd_in_different_processes_stays_separate() {
        let mut table = FdTable::new();
        table.apply(open("a", 3, OpenTarget::Absolute("/x".to_owned())));
        table.apply(open("b", 3, OpenTarget::Absolute("/y".to_owned())));
        assert_eq!(table.path_of("a", 3), Some(Path::new("/x")));
        assert_eq!(table.path_of("b", 3), Some(Path::new("/y")));
        assert_eq!(table.len(), 2);
    }

    #[test]
    fn zero_byte_io_is_dropped() {
        let mut table = FdTable::new();
        let empty = TraceLine::Io {
            process: "cat".into(),
            fd: 5,
            op: IoOp::Read,
            bytes: 0,
        };
        assert_eq!(table.apply(empty), None);
    }
}
