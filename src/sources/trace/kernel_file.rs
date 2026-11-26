//! Windows `Microsoft-Windows-Kernel-File` ETW events, and resolving file objects back to paths.
//!
//! This module holds no Windows API calls, so it builds and is tested on every platform. The
//! Windows backend parses ETW records into [`KernelFileEvent`]s and feeds them to a
//! [`HandleTable`].
//!
//! The kernel names files by device (`\Device\HarddiskVolume3\Users\me\a.txt`). A [`DeviceMap`],
//! built from each drive letter's device, turns those into the paths users know (`C:\Users\me\a.txt`).

use std::{collections::HashMap, path::PathBuf};

use super::parse::IoOp;

/// The `Microsoft-Windows-Kernel-File` provider.
pub const PROVIDER_GUID: &str = "EDD08927-9CC4-4E65-B970-C2560FB5C289";

/// Provider keywords to enable: file names, creates (opens), reads and writes.
pub const KEYWORDS: u64 = keyword::FILENAME | keyword::CREATE | keyword::READ | keyword::WRITE;

/// Keyword bits from the provider's manifest.
pub mod keyword {
    pub const FILENAME: u64 = 0x10;
    pub const CREATE: u64 = 0x80;
    pub const READ: u64 = 0x100;
    pub const WRITE: u64 = 0x200;
}

/// Event ids from the provider's manifest.
pub mod event_id {
    /// A file key was given a name (fields `FileKey`, `FileName`).
    pub const NAME_CREATE: u16 = 10;
    /// A file key's name went away (fields `FileKey`, `FileName`).
    pub const NAME_DELETE: u16 = 11;
    /// A file was opened (fields `FileObject`, `FileName`, ...).
    pub const CREATE: u16 = 12;
    /// A file object was closed (fields `FileObject`, `FileKey`, ...).
    pub const CLOSE: u16 = 14;
    /// Bytes were read (fields `FileObject`, `FileKey`, `IOSize`, ...).
    pub const READ: u16 = 15;
    /// Bytes were written (fields `FileObject`, `FileKey`, `IOSize`, ...).
    pub const WRITE: u16 = 16;
}

/// Upper bound on tracked file objects and keys, so handles never closed in view cannot leak.
const TABLE_CAPACITY: usize = 200_000;

/// The parts of a Kernel-File event that matter for attributing bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KernelFileEvent {
    /// `key` (one per open file, shared by its handles) now has the kernel path `name`.
    Name { key: u64, name: String },
    /// `key` no longer names a file.
    NameDelete { key: u64 },
    /// A handle `object` was opened on the kernel path `name`.
    Create { object: u64, name: String },
    /// Handle `object` was closed.
    Close { object: u64 },
    /// `bytes` were read or written through handle `object` on file `key`.
    Io {
        object: u64,
        key: u64,
        op: IoOp,
        bytes: u64,
    },
}

/// Translates kernel device paths to drive-letter paths.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceMap {
    /// `(device, drive)` pairs such as `("\Device\HarddiskVolume3", "C:")`, longest device first.
    entries: Vec<(String, String)>,
}

impl DeviceMap {
    /// Builds a map from `(device, drive)` pairs.
    #[must_use]
    pub fn new(entries: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut entries: Vec<(String, String)> = entries.into_iter().collect();
        // Longest first, so `HarddiskVolume10` is tried before `HarddiskVolume1`.
        entries.sort_by_key(|(device, _)| std::cmp::Reverse(device.len()));
        Self { entries }
    }

    /// The drive-letter path for a kernel path, or `None` for devices without a drive letter
    /// (named pipes, the console, network redirectors).
    #[must_use]
    pub fn to_dos(&self, kernel_path: &str) -> Option<PathBuf> {
        self.entries.iter().find_map(|(device, drive)| {
            let head = kernel_path.get(..device.len())?;
            let rest = kernel_path.get(device.len()..)?;
            let at_boundary = rest.is_empty() || rest.starts_with('\\');
            (head.eq_ignore_ascii_case(device) && at_boundary).then(|| {
                let rest = if rest.is_empty() { "\\" } else { rest };
                PathBuf::from(format!("{drive}{rest}"))
            })
        })
    }
}

/// Bytes moved through one handle, with the file it refers to if known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileIo {
    pub path: Option<PathBuf>,
    pub op: IoOp,
    pub bytes: u64,
}

/// Remembers which path each file object (handle) and file key refers to.
///
/// File objects come from opens seen during the trace. File keys also come from the provider's
/// name events, which can name files opened before tracing began.
#[derive(Debug, Default)]
pub struct HandleTable {
    devices: DeviceMap,
    objects: HashMap<u64, PathBuf>,
    keys: HashMap<u64, PathBuf>,
}

impl HandleTable {
    #[must_use]
    pub fn new(devices: DeviceMap) -> Self {
        Self {
            devices,
            ..Self::default()
        }
    }

    /// Updates the table from one event and returns the resolved I/O, if it was I/O.
    pub fn apply(&mut self, event: KernelFileEvent) -> Option<FileIo> {
        match event {
            KernelFileEvent::Name { key, name } => {
                let path = self.devices.to_dos(&name);
                remember(&mut self.keys, key, path);
                None
            }
            KernelFileEvent::NameDelete { key } => {
                self.keys.remove(&key);
                None
            }
            KernelFileEvent::Create { object, name } => {
                let path = self.devices.to_dos(&name);
                remember(&mut self.objects, object, path);
                None
            }
            KernelFileEvent::Close { object } => {
                self.objects.remove(&object);
                None
            }
            KernelFileEvent::Io { bytes: 0, .. } => None,
            KernelFileEvent::Io {
                object,
                key,
                op,
                bytes,
            } => {
                let path = self
                    .objects
                    .get(&object)
                    .or_else(|| self.keys.get(&key))
                    .cloned();
                Some(FileIo { path, op, bytes })
            }
        }
    }
}

/// Stores `path` under `id`, or forgets `id` when the path has no drive letter, so a reused id
/// never keeps pointing at an old file.
fn remember(table: &mut HashMap<u64, PathBuf>, id: u64, path: Option<PathBuf>) {
    match path {
        Some(path) => {
            if table.len() >= TABLE_CAPACITY {
                table.clear();
            }
            table.insert(id, path);
        }
        None => {
            table.remove(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn devices() -> DeviceMap {
        DeviceMap::new([
            (r"\Device\HarddiskVolume1".to_owned(), "D:".to_owned()),
            (r"\Device\HarddiskVolume10".to_owned(), "E:".to_owned()),
            (r"\Device\HarddiskVolume3".to_owned(), "C:".to_owned()),
        ])
    }

    fn dos(path: &str) -> Option<PathBuf> {
        Some(PathBuf::from(path))
    }

    #[test]
    fn device_paths_become_drive_letter_paths() {
        let map = devices();
        assert_eq!(
            map.to_dos(r"\Device\HarddiskVolume3\Users\me\a.txt"),
            dos(r"C:\Users\me\a.txt")
        );
        assert_eq!(map.to_dos(r"\Device\HarddiskVolume3"), dos(r"C:\"));
        assert_eq!(
            map.to_dos(r"\device\harddiskvolume3\x"),
            dos(r"C:\x"),
            "device names compare case-insensitively"
        );
    }

    #[test]
    fn similar_device_numbers_are_not_confused() {
        let map = devices();
        assert_eq!(map.to_dos(r"\Device\HarddiskVolume10\x"), dos(r"E:\x"));
        assert_eq!(map.to_dos(r"\Device\HarddiskVolume1\x"), dos(r"D:\x"));
        assert_eq!(map.to_dos(r"\Device\HarddiskVolume30\x"), None);
    }

    #[test]
    fn devices_without_a_drive_letter_have_no_path() {
        let map = devices();
        assert_eq!(map.to_dos(r"\Device\NamedPipe\chrome.1234"), None);
        assert_eq!(map.to_dos(r"\Device\ConDrv\Output"), None);
        assert_eq!(map.to_dos(""), None);
    }

    #[test]
    fn handles_resolve_to_paths_until_closed() {
        let mut table = HandleTable::new(devices());
        let name = r"\Device\HarddiskVolume3\src\main.rs".to_owned();
        assert_eq!(
            table.apply(KernelFileEvent::Create { object: 7, name }),
            None
        );
        let read = KernelFileEvent::Io {
            object: 7,
            key: 70,
            op: IoOp::Read,
            bytes: 512,
        };
        assert_eq!(
            table.apply(read.clone()),
            Some(FileIo {
                path: dos(r"C:\src\main.rs"),
                op: IoOp::Read,
                bytes: 512
            })
        );
        table.apply(KernelFileEvent::Close { object: 7 });
        assert_eq!(table.apply(read).and_then(|io| io.path), None);
    }

    #[test]
    fn file_keys_name_files_opened_before_the_trace() {
        let mut table = HandleTable::new(devices());
        let name = r"\Device\HarddiskVolume3\data\app.db".to_owned();
        table.apply(KernelFileEvent::Name { key: 99, name });
        let write = KernelFileEvent::Io {
            object: 1234,
            key: 99,
            op: IoOp::Write,
            bytes: 4096,
        };
        assert_eq!(
            table.apply(write.clone()).and_then(|io| io.path),
            dos(r"C:\data\app.db")
        );
        table.apply(KernelFileEvent::NameDelete { key: 99 });
        assert_eq!(table.apply(write).and_then(|io| io.path), None);
    }

    #[test]
    fn a_reused_handle_opened_on_a_pipe_forgets_its_old_file() {
        let mut table = HandleTable::new(devices());
        let file = r"\Device\HarddiskVolume3\old.txt".to_owned();
        table.apply(KernelFileEvent::Create {
            object: 5,
            name: file,
        });
        let pipe = r"\Device\NamedPipe\x".to_owned();
        table.apply(KernelFileEvent::Create {
            object: 5,
            name: pipe,
        });
        let io = KernelFileEvent::Io {
            object: 5,
            key: 0,
            op: IoOp::Write,
            bytes: 10,
        };
        assert_eq!(table.apply(io).and_then(|io| io.path), None);
    }

    #[test]
    fn zero_byte_io_is_dropped() {
        let mut table = HandleTable::new(devices());
        let empty = KernelFileEvent::Io {
            object: 1,
            key: 1,
            op: IoOp::Read,
            bytes: 0,
        };
        assert_eq!(table.apply(empty), None);
    }

    #[test]
    fn keywords_cover_names_opens_reads_and_writes() {
        assert_eq!(KEYWORDS, 0x10 | 0x80 | 0x100 | 0x200);
    }
}
