//! Windows backend: a real-time ETW session on the `Microsoft-Windows-Kernel-File` provider.
//!
//! Needs an Administrator terminal. ETW sessions outlive the process that started them, so a
//! session left behind by a crashed run is stopped and replaced on the next start.

use std::{
    collections::HashMap,
    fmt, io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, anyhow};
use ferrisetw::{
    EventRecord, SchemaLocator, UserTrace,
    native::EvntraceNativeError,
    parser::{Parser, Pointer},
    provider::Provider,
    trace::{TraceError, TraceTrait, stop_trace_by_name},
};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
use windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW;

use super::{
    kernel_file::{DeviceMap, HandleTable, KEYWORDS, KernelFileEvent, PROVIDER_GUID, event_id},
    parse::{IoOp, TraceIo},
    session::Aggregate,
    session::spawn_thread,
};

/// Name of our ETW session; one DiskFlow trace runs at a time.
const SESSION_NAME: &str = "DiskFlow";
/// UTF-16 units for one `QueryDosDeviceW` answer; device names are far shorter.
const DEVICE_BUFFER_LEN: usize = 1024;
/// Least time between process-table refreshes when an unknown pid shows up.
const NAME_REFRESH_MIN: Duration = Duration::from_secs(1);
/// Most time between refreshes, so a reused pid is not shown under its old name for long.
const NAME_REFRESH_MAX: Duration = Duration::from_secs(10);
/// `ERROR_ACCESS_DENIED`, as a Win32 code and as the HRESULT ETW reports it in.
const ACCESS_DENIED: [u32; 2] = [5, 0x8007_0005];

/// A running ETW session. Dropping it stops the session.
pub(super) struct EtwSession {
    // Boxed: the session struct is large and lives inside a small enum in `main`.
    _trace: Box<UserTrace>,
}

impl fmt::Debug for EtwSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EtwSession")
            .field("name", &SESSION_NAME)
            .finish()
    }
}

/// What the event callback needs between events.
struct State {
    table: HandleTable,
    names: ProcessNames,
    excluded: Vec<u32>,
}

/// Starts the Kernel-File trace for every process except `excluded`, feeding `aggregate`.
pub(super) fn spawn(
    aggregate: &Arc<Mutex<Aggregate>>,
    excluded: &[u32],
) -> anyhow::Result<EtwSession> {
    let state = Arc::new(Mutex::new(State {
        table: HandleTable::new(device_map()),
        names: ProcessNames::new()?,
        excluded: excluded.to_vec(),
    }));
    let provider = || {
        let (state, aggregate) = (Arc::clone(&state), Arc::clone(aggregate));
        Provider::by_guid(PROVIDER_GUID)
            .any(KEYWORDS)
            .add_callback(move |record: &EventRecord, locator: &SchemaLocator| {
                on_event(record, locator, &state, &aggregate);
            })
            .build()
    };
    let start = || {
        UserTrace::new()
            .named(SESSION_NAME.to_owned())
            .enable(provider())
            .start()
    };
    let (trace, handle) = match start() {
        Err(TraceError::EtwNativeError(EvntraceNativeError::AlreadyExist)) => {
            // Left behind by a run that did not stop its session; ETW keeps those alive.
            stop_trace_by_name(SESSION_NAME)
                .map_err(|err| anyhow!("stopping a leftover DiskFlow trace session: {err:?}"))?;
            start().map_err(explain)?
        }
        started => started.map_err(explain)?,
    };
    // Processing blocks until the session stops, whether we stop it or ETW gives up.
    let aggregate = Arc::clone(aggregate);
    spawn_thread("etw-processor", move || {
        let _ = UserTrace::process_from_handle(handle);
        aggregate
            .lock()
            .expect("trace aggregate lock poisoned")
            .finish();
    })?;
    Ok(EtwSession {
        _trace: Box::new(trace),
    })
}

/// Turns an ETW start failure into advice, most often "run as Administrator".
fn explain(err: TraceError) -> anyhow::Error {
    match err {
        TraceError::EtwNativeError(EvntraceNativeError::IoError(io)) if is_access_denied(&io) => {
            anyhow!("--trace needs an Administrator terminal: right-click it, Run as administrator")
        }
        other => anyhow!("starting the ETW file trace: {other:?}"),
    }
}

fn is_access_denied(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::PermissionDenied
        || err
            .raw_os_error()
            .is_some_and(|code| ACCESS_DENIED.contains(&code.cast_unsigned()))
}

fn on_event(
    record: &EventRecord,
    locator: &SchemaLocator,
    state: &Mutex<State>,
    aggregate: &Mutex<Aggregate>,
) {
    let pid = record.process_id();
    let event = parse_event(record, locator);
    let recognised = event.is_some();
    let io = {
        let mut state = state.lock().expect("trace state lock poisoned");
        if state.excluded.contains(&pid) {
            None
        } else {
            event
                .and_then(|event| state.table.apply(event))
                .map(|io| TraceIo {
                    process: state.names.name(pid),
                    path: io.path,
                    op: io.op,
                    bytes: io.bytes,
                })
        }
    };
    let mut aggregate = aggregate.lock().expect("trace aggregate lock poisoned");
    aggregate.count(recognised);
    if let Some(io) = io {
        aggregate.add(io);
    }
}

/// Decodes the Kernel-File events we use; `None` for others or on a schema mismatch.
fn parse_event(record: &EventRecord, locator: &SchemaLocator) -> Option<KernelFileEvent> {
    let id = record.event_id();
    let wanted = [
        event_id::NAME_CREATE,
        event_id::NAME_DELETE,
        event_id::CREATE,
        event_id::CLOSE,
        event_id::READ,
        event_id::WRITE,
    ];
    if !wanted.contains(&id) {
        return None;
    }
    let schema = locator.event_schema(record).ok()?;
    let parser = Parser::create(record, &schema);
    let pointer = |field: &str| {
        let value: Pointer = parser.try_parse(field).ok()?;
        u64::try_from(*value).ok()
    };
    let text = |field: &str| parser.try_parse::<String>(field).ok();
    let size = || {
        let narrow = parser.try_parse::<u32>("IOSize").ok().map(u64::from);
        narrow.or_else(|| parser.try_parse::<u64>("IOSize").ok())
    };
    match id {
        event_id::NAME_CREATE => Some(KernelFileEvent::Name {
            key: pointer("FileKey")?,
            name: text("FileName")?,
        }),
        event_id::NAME_DELETE => Some(KernelFileEvent::NameDelete {
            key: pointer("FileKey")?,
        }),
        event_id::CREATE => Some(KernelFileEvent::Create {
            object: pointer("FileObject")?,
            name: text("FileName")?,
        }),
        event_id::CLOSE => Some(KernelFileEvent::Close {
            object: pointer("FileObject")?,
        }),
        event_id::READ | event_id::WRITE => Some(KernelFileEvent::Io {
            object: pointer("FileObject")?,
            key: pointer("FileKey")?,
            op: if id == event_id::READ {
                IoOp::Read
            } else {
                IoOp::Write
            },
            bytes: size()?,
        }),
        _ => None,
    }
}

/// Process names by pid. ETW events carry only the pid.
struct ProcessNames {
    system: System,
    names: HashMap<u32, String>,
    refreshed: Option<Instant>,
}

impl ProcessNames {
    fn new() -> anyhow::Result<Self> {
        Ok(Self {
            system: System::new().context("reading process information")?,
            names: HashMap::new(),
            refreshed: None,
        })
    }

    fn name(&mut self, pid: u32) -> String {
        let age = self.refreshed.map(|at| at.elapsed());
        let known = self.names.contains_key(&pid);
        let due = match age {
            None => true,
            Some(age) if known => age >= NAME_REFRESH_MAX,
            Some(age) => age >= NAME_REFRESH_MIN,
        };
        if due {
            self.refresh();
        }
        self.names
            .get(&pid)
            .cloned()
            .unwrap_or_else(|| format!("pid {pid}"))
    }

    fn refresh(&mut self) {
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing(),
        );
        self.names = self
            .system
            .processes()
            .iter()
            .map(|(pid, process)| (pid.as_u32(), process.name().to_string_lossy().into_owned()))
            .collect();
        self.refreshed = Some(Instant::now());
    }
}

/// The kernel device behind each drive letter, e.g. `\Device\HarddiskVolume3` for `C:`.
fn device_map() -> DeviceMap {
    DeviceMap::new(('A'..='Z').filter_map(|letter| {
        let drive = format!("{letter}:");
        dos_device_target(&drive).map(|device| (device, drive))
    }))
}

#[expect(
    unsafe_code,
    reason = "QueryDosDeviceW is a plain Win32 call with no safe wrapper in std or windows-sys"
)]
fn dos_device_target(drive: &str) -> Option<String> {
    let name: Vec<u16> = drive.encode_utf16().chain(std::iter::once(0)).collect();
    let mut buffer = vec![0_u16; DEVICE_BUFFER_LEN];
    let capacity = u32::try_from(buffer.len()).ok()?;
    // SAFETY: `name` is a NUL-terminated UTF-16 string and `buffer` is a writable array of
    // exactly `capacity` u16 units. Both outlive the call, and QueryDosDeviceW writes at most
    // `capacity` units into `buffer`, returning how many it wrote (0 on failure).
    let written = unsafe { QueryDosDeviceW(name.as_ptr(), buffer.as_mut_ptr(), capacity) };
    let written = usize::try_from(written).ok()?;
    // The answer is a list of NUL-terminated strings; the first is the current mapping.
    let target = buffer.get(..written)?.split(|&unit| unit == 0).next()?;
    (!target.is_empty()).then(|| String::from_utf16_lossy(target))
}
