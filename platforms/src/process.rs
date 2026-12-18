mod procfs;

#[cfg(target_os = "linux")]
pub(crate) use procfs::parse_status_rss;
pub use procfs::{LinuxStat, parse_linux_stat, parse_smaps_rollup};

use serde::{Deserialize, Serialize};
use std::{fmt, io, path::PathBuf};

/// keep the server's pipe endpoints out of detached workers. redirecting
/// a child's three standard handles alone leaves the original inheritable
/// handles open on windows, delaying eof until the last worker exits.
#[cfg(windows)]
pub fn isolate_stdio() -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{
        HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
    };
    for handle in [
        io::stdin().as_raw_handle(),
        io::stdout().as_raw_handle(),
        io::stderr().as_raw_handle(),
    ] {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            continue;
        }
        // safety: these are borrowed standard handles of this process.
        // only the child-inheritance flag changes. ownership is unchanged.
        if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    AccessDenied,
    ProcessGone,
    InstanceChanged,
    InvalidInput,
    MissingTool,
    UnsupportedFormat,
    SymbolMismatch,
    CollectorFailure,
    CleanupPending,
    Timeout,
    LimitExceeded,
    Io,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
}

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::InvalidInput, message)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}
impl std::error::Error for Error {}
impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        let kind = match error.kind() {
            io::ErrorKind::PermissionDenied => ErrorKind::AccessDenied,
            io::ErrorKind::NotFound => ErrorKind::ProcessGone,
            _ => ErrorKind::Io,
        };
        Self::new(kind, error.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessInstance {
    pub platform: String,
    pub pid: u32,
    pub parent_pid: Option<u32>,
    pub boot_identity: Option<String>,
    pub namespace: Option<String>,
    pub start_identity: String,
    pub executable: Option<PathBuf>,
    pub name: String,
}

impl ProcessInstance {
    pub fn same_instance(&self, other: &Self) -> bool {
        self.platform == other.platform
            && self.pid == other.pid
            && self.boot_identity == other.boot_identity
            && self.namespace == other.namespace
            && self.start_identity == other.start_identity
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counter {
    pub raw: u64,
    pub nanoseconds_numerator: u64,
    pub denominator: u64,
    pub source_unit: String,
}

impl Counter {
    pub fn new(raw: u64, numerator: u64, denominator: u64, unit: &str) -> Result<Self> {
        if numerator == 0 || denominator == 0 {
            return Err(Error::invalid("counter scale must be positive"));
        }
        Ok(Self {
            raw,
            nanoseconds_numerator: numerator,
            denominator,
            source_unit: unit.into(),
        })
    }
    pub fn nanoseconds(&self) -> Result<u64> {
        if self.denominator == 0 || self.nanoseconds_numerator == 0 {
            return Err(Error::invalid("counter denominator is zero"));
        }
        let value = u128::from(self.raw) * u128::from(self.nanoseconds_numerator)
            / u128::from(self.denominator);
        u64::try_from(value).map_err(|_| Error::invalid("counter duration exceeds u64 nanoseconds"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryReading {
    pub definition: String,
    pub bytes: u64,
    pub approximate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcquisitionWindow {
    pub clock: String,
    pub start_ns: u64,
    pub end_ns: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceSnapshot {
    pub instance: ProcessInstance,
    pub acquired: AcquisitionWindow,
    pub user_cpu: Counter,
    pub system_cpu: Counter,
    pub memory: Vec<MemoryReading>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnavailableTarget {
    pub pid: u32,
    pub error: Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Discovery {
    pub processes: Vec<ProcessInstance>,
    pub unavailable: Vec<UnavailableTarget>,
}

pub(crate) fn validate_pid(pid: u32) -> Result<()> {
    if pid == 0 || pid > i32::MAX as u32 {
        return Err(Error::invalid(
            "pid is outside the supported process-id range",
        ));
    }
    Ok(())
}
/// check one process identity without enumerating other processes for parent metadata.
pub fn inspect_identity(pid: u32) -> Result<ProcessInstance> {
    validate_pid(pid)?;
    crate::os::inspect_identity(pid)
}
pub fn inspect_process(pid: u32) -> Result<ProcessInstance> {
    validate_pid(pid)?;
    crate::os::inspect(pid)
}

#[cfg(windows)]
pub fn discover_processes() -> Result<Discovery> {
    crate::os::discover()
}
#[cfg(not(windows))]
pub fn discover_processes() -> Result<Discovery> {
    let mut result = Discovery {
        processes: Vec::new(),
        unavailable: Vec::new(),
    };
    for pid in crate::os::pids()? {
        match inspect_process(pid) {
            Ok(process) => result.processes.push(process),
            Err(error) => result.unavailable.push(UnavailableTarget { pid, error }),
        }
    }
    Ok(result)
}

pub fn read_resources(expected: &ProcessInstance) -> Result<ResourceSnapshot> {
    validate_pid(expected.pid)?;
    let start_ns = crate::os::monotonic_ns()?;
    let before = crate::os::inspect_identity(expected.pid)?;
    if !expected.same_instance(&before) {
        return Err(Error::new(
            ErrorKind::InstanceChanged,
            "process instance changed before resource read",
        ));
    }
    let (user_cpu, system_cpu, memory) = crate::os::resources(expected.pid)?;
    let after = crate::os::inspect_identity(expected.pid)?;
    if !expected.same_instance(&after) {
        return Err(Error::new(
            ErrorKind::InstanceChanged,
            "process instance changed during resource read",
        ));
    }
    let end_ns = crate::os::monotonic_ns()?;
    if end_ns < start_ns {
        return Err(Error::new(
            ErrorKind::CollectorFailure,
            "monotonic clock moved backwards",
        ));
    }
    Ok(ResourceSnapshot {
        instance: after,
        acquired: AcquisitionWindow {
            clock: crate::os::clock_identity()?,
            start_ns,
            end_ns,
        },
        user_cpu,
        system_cpu,
        memory,
    })
}
