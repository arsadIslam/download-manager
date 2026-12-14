use crate::{registry, *};
use download_manager_core::{
    DownloadError, DownloadExpectations, DownloadId, DownloadManager, DownloadState, ManagerConfig,
    ManagerError, Snapshot,
};
use std::future::Future;
use std::path::PathBuf;
use std::ptr;
use std::slice;
use std::str;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::runtime::{Builder, Runtime};

type Result<T> = std::result::Result<T, u32>;

fn status(operation: impl FnOnce() -> Result<()>) -> u32 {
    operation().err().unwrap_or(DM_OK)
}

pub(super) fn wait<T>(
    operation: impl Future<Output = std::result::Result<T, ManagerError>>,
) -> Result<T> {
    // Only manager command futures are driven here. Network I/O lives on the
    // core's worker runtimes. Handle::block_on works concurrently on foreign threads.
    static RUNTIME: OnceLock<std::result::Result<Runtime, u32>> = OnceLock::new();
    let runtime = RUNTIME
        .get_or_init(|| Builder::new_current_thread().build().map_err(|_| DM_WORKER))
        .as_ref()
        .map_err(|code| *code)?;
    runtime.handle().block_on(operation).map_err(manager_error)
}

pub(super) fn manager_error(error: ManagerError) -> u32 {
    match error {
        ManagerError::Closed => DM_CLOSED,
        ManagerError::AlreadyOpen => DM_ALREADY_OPEN,
        ManagerError::PrivateStore => DM_PRIVATE_STORE,
        ManagerError::SchemaVersion => DM_SCHEMA_VERSION,
        ManagerError::Database => DM_DATABASE,
        ManagerError::UnknownDownload => DM_UNKNOWN_DOWNLOAD,
        ManagerError::InvalidState(_) => DM_INVALID_STATE,
        ManagerError::DestinationClaimed => DM_DESTINATION_CLAIMED,
        ManagerError::RetryDeferred => DM_RETRY_DEFERRED,
        ManagerError::RetryDeadlineUnknown => DM_RETRY_DEADLINE_UNKNOWN,
        ManagerError::TooLate => DM_TOO_LATE,
        ManagerError::StaleGeneration => DM_STALE_ATTEMPT,
        ManagerError::Capacity => DM_CAPACITY,
        ManagerError::Worker => DM_WORKER,
        ManagerError::Transfer(error) => match error {
            DownloadError::InvalidUrl | DownloadError::Configuration(_) => DM_CONFIGURATION,
            DownloadError::Status(_) | DownloadError::Redirect | DownloadError::Framing(_) => {
                DM_HTTP
            }
            DownloadError::ConnectTimeout
            | DownloadError::HeaderTimeout
            | DownloadError::BodyTimeout => DM_TIMEOUT,
            DownloadError::Connect | DownloadError::Transport | DownloadError::Body => DM_NETWORK,
            DownloadError::Length | DownloadError::Digest | DownloadError::Readback => DM_INTEGRITY,
            DownloadError::Limit => DM_CAPACITY,
            DownloadError::DestinationExists => DM_DESTINATION_CONFLICT,
            DownloadError::PublishedPathUnavailable => DM_PUBLICATION_UNCERTAIN,
            DownloadError::Storage(_) | DownloadError::DestinationUnavailable => DM_STORAGE,
            DownloadError::Worker => DM_WORKER,
        },
    }
}

fn snapshot_code(value: Option<&str>) -> u32 {
    match value {
        None => DM_OK,
        Some("configuration") => DM_CONFIGURATION,
        Some("http") => DM_HTTP,
        Some("timeout") => DM_TIMEOUT,
        Some("network") => DM_NETWORK,
        Some("integrity") => DM_INTEGRITY,
        Some("capacity") => DM_CAPACITY,
        Some("destination_conflict") => DM_DESTINATION_CONFLICT,
        Some("publication_uncertain") => DM_PUBLICATION_UNCERTAIN,
        Some("storage") => DM_STORAGE,
        Some("worker") => DM_WORKER,
        Some("database") => DM_DATABASE,
        Some("staging_changed") => DM_STAGING_CHANGED,
        Some("representation_changed") => DM_REPRESENTATION_CHANGED,
        Some("publication_sync_pending") => DM_PUBLICATION_SYNC_PENDING,
        Some("publication_cleanup_uncertain") => DM_PUBLICATION_CLEANUP_UNCERTAIN,
        Some(_) => DM_INTERNAL,
    }
}

fn state_code(state: DownloadState) -> u32 {
    match state {
        DownloadState::Queued => DM_QUEUED,
        DownloadState::Connecting => DM_CONNECTING,
        DownloadState::Downloading => DM_DOWNLOADING,
        DownloadState::Pausing => DM_PAUSING,
        DownloadState::Paused => DM_PAUSED,
        DownloadState::Retrying => DM_RETRYING,
        DownloadState::Verifying => DM_VERIFYING,
        DownloadState::Finalizing => DM_FINALIZING,
        DownloadState::Completed => DM_COMPLETED,
        DownloadState::Failed => DM_FAILED,
        DownloadState::Cancelled => DM_CANCELLED,
    }
}

fn milliseconds(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn config_record() -> DmConfigV1 {
    let config = ManagerConfig::default();
    DmConfigV1 {
        size: size_of::<DmConfigV1>() as u32,
        max_bytes: config.transfer.max_bytes,
        max_staging_bytes: config.max_staging_bytes,
        checkpoint_bytes: config.checkpoint_bytes,
        checkpoint_interval_ms: milliseconds(config.checkpoint_interval),
        connect_timeout_ms: milliseconds(config.transfer.connect_timeout),
        header_timeout_ms: milliseconds(config.transfer.header_timeout),
        no_progress_timeout_ms: milliseconds(config.transfer.no_progress_timeout),
        retry_base_ms: milliseconds(config.retry.base_delay),
        retry_max_ms: milliseconds(config.retry.max_delay),
        max_redirects: u32::try_from(config.transfer.max_redirects)
            .expect("default redirect limit"),
        max_retries: config.retry.max_retries,
        ..DmConfigV1::default()
    }
}

fn manager_config(input: DmConfigV1, pem: Vec<u8>) -> Result<ManagerConfig> {
    if input.flags & !(DM_CONFIG_TRUSTED_LENGTH | DM_CONFIG_TRUSTED_SHA256) != 0 {
        return Err(DM_INCOMPATIBLE_ABI);
    }
    Ok(ManagerConfig {
        transfer: download_manager_core::DownloadConfig {
            max_bytes: input.max_bytes,
            connect_timeout: Duration::from_millis(input.connect_timeout_ms),
            header_timeout: Duration::from_millis(input.header_timeout_ms),
            no_progress_timeout: Duration::from_millis(input.no_progress_timeout_ms),
            max_redirects: usize::try_from(input.max_redirects).map_err(|_| DM_CONFIGURATION)?,
            trusted_length: (input.flags & DM_CONFIG_TRUSTED_LENGTH != 0)
                .then_some(input.trusted_length),
            trusted_sha256: (input.flags & DM_CONFIG_TRUSTED_SHA256 != 0)
                .then_some(input.trusted_sha256),
            trusted_root_pem: (!pem.is_empty()).then_some(pem),
        },
        retry: download_manager_core::RetryPolicy {
            base_delay: Duration::from_millis(input.retry_base_ms),
            max_delay: Duration::from_millis(input.retry_max_ms),
            max_retries: input.max_retries,
        },
        checkpoint_bytes: input.checkpoint_bytes,
        checkpoint_interval: Duration::from_millis(input.checkpoint_interval_ms),
        max_staging_bytes: input.max_staging_bytes,
    })
}

pub(super) fn record(snapshot: &Snapshot, offset: u64, length: u64) -> DmSnapshotV1 {
    let mut flags = 0;
    if snapshot.expected_length.is_some() {
        flags |= DM_HAS_TOTAL;
    }
    if snapshot.bytes_per_second.is_some() {
        flags |= DM_HAS_SPEED;
    }
    if snapshot.eta.is_some() {
        flags |= DM_HAS_ETA;
    }
    if snapshot.retry_at_ms.is_some() {
        flags |= DM_HAS_RETRY_DEADLINE;
    }
    if snapshot.retry_deadline_unknown {
        flags |= DM_RETRY_DEADLINE_UNVERIFIED;
    }
    DmSnapshotV1 {
        id: snapshot.id.number(),
        generation: snapshot.generation,
        received_bytes: snapshot.received_bytes,
        written_bytes: snapshot.written_bytes,
        durable_bytes: snapshot.durable_bytes,
        initial_durable_bytes: snapshot.initial_durable_bytes,
        newly_received_bytes: snapshot.newly_received_bytes,
        expected_length: snapshot.expected_length.unwrap_or_default(),
        bytes_per_second: snapshot.bytes_per_second.unwrap_or_default(),
        eta_ms: snapshot.eta.map_or(0, milliseconds),
        retry_at_ms: snapshot.retry_at_ms.unwrap_or_default(),
        created_at_ms: snapshot.created_at_ms,
        updated_at_ms: snapshot.updated_at_ms,
        destination_offset: offset,
        destination_length: length,
        state: state_code(snapshot.state),
        flags,
        retry_count: snapshot.retry_count,
        error_code: snapshot_code(snapshot.error_category.as_deref()),
        publication_warning: snapshot_code(snapshot.publication_warning.as_deref()),
        reserved: 0,
    }
}

fn check_buffer<T>(pointer: *const T, count: u64) -> Result<usize> {
    let count = usize::try_from(count).map_err(|_| DM_INVALID_ARGUMENT)?;
    if count == 0 {
        return Ok(0);
    }
    let bytes = count
        .checked_mul(size_of::<T>())
        .ok_or(DM_INVALID_ARGUMENT)?;
    if pointer.is_null()
        || !pointer.is_aligned()
        || bytes > isize::MAX as usize
        || pointer.addr().checked_add(bytes).is_none()
    {
        return Err(DM_INVALID_ARGUMENT);
    }
    Ok(count)
}

unsafe fn copy_input(pointer: *const u8, len: u64) -> Result<Vec<u8>> {
    let len = check_buffer(pointer, len)?;
    if len == 0 {
        return Ok(Vec::new());
    }
    // SAFETY: control checks what can be validated; the caller provides live readable bytes.
    Ok(unsafe { slice::from_raw_parts(pointer, len) }.to_vec())
}

unsafe fn string(pointer: *const u8, len: u64) -> Result<String> {
    // SAFETY: forwards the same caller-provided read range.
    let bytes = unsafe { copy_input(pointer, len)? };
    if bytes.is_empty() || bytes.contains(&0) {
        return Err(DM_INVALID_ARGUMENT);
    }
    String::from_utf8(bytes).map_err(|_| DM_INVALID_UTF8)
}

unsafe fn read_config(config: *const DmConfigV1) -> Result<DmConfigV1> {
    if config.is_null() {
        return Ok(config_record());
    }
    check_buffer(config.cast::<u32>(), 1)?;
    // SAFETY: the config prefix is readable by contract even for an unsupported record size.
    let size = unsafe { config.cast::<u32>().read() };
    if size as usize != size_of::<DmConfigV1>() {
        return Err(DM_INCOMPATIBLE_ABI);
    }
    check_buffer(config, 1)?;
    // SAFETY: the size is supported and the caller supplies initialized storage for the full record.
    Ok(unsafe { config.read() })
}

pub(super) unsafe fn abi_version() -> u32 {
    DM_ABI_VERSION
}

pub(super) unsafe fn config_init(out: *mut DmConfigV1) -> u32 {
    status(|| {
        check_buffer(out, 1)?;
        // SAFETY: the caller supplies writable storage for one config record.
        unsafe { out.write(config_record()) };
        Ok(())
    })
}

pub(super) unsafe fn open(
    path: *const u8,
    path_len: u64,
    config: *const DmConfigV1,
    pem: *const u8,
    pem_len: u64,
    out: *mut u64,
) -> u32 {
    status(|| {
        check_buffer(out, 1)?;
        // SAFETY: all reads are from the explicitly borrowed, non-overlapping call inputs.
        let (path, config, pem) = unsafe {
            (
                string(path, path_len)?,
                read_config(config)?,
                copy_input(pem, pem_len)?,
            )
        };
        let manager = wait(DownloadManager::open(
            PathBuf::from(path),
            manager_config(config, pem)?,
        ))?;
        let handle = registry::insert(manager)?;
        // SAFETY: out points to one writable scalar for this call.
        unsafe { out.write(handle) };
        Ok(())
    })
}

pub(super) unsafe fn add(
    handle: u64,
    url: *const u8,
    url_len: u64,
    destination: *const u8,
    destination_len: u64,
    out: *mut i64,
) -> u32 {
    // SAFETY: the same borrowed inputs and output are validated by add_request.
    status(|| unsafe {
        add_request(
            handle,
            (url, url_len),
            (destination, destination_len),
            None,
            out,
        )
    })
}

pub(super) unsafe fn add_with_expectations(
    handle: u64,
    url: *const u8,
    url_len: u64,
    destination: *const u8,
    destination_len: u64,
    expectations: *const DmExpectationsV1,
    out: *mut i64,
) -> u32 {
    status(|| {
        check_buffer(expectations.cast::<u32>(), 1)?;
        // SAFETY: the caller supplies the readable size prefix even for an unsupported record.
        if unsafe { expectations.cast::<u32>().read() } as usize != size_of::<DmExpectationsV1>() {
            return Err(DM_INCOMPATIBLE_ABI);
        }
        check_buffer(expectations, 1)?;
        // SAFETY: the caller supplies the full initialized V1 record.
        let expected = unsafe { expectations.read() };
        if expected.flags & !(DM_CONFIG_TRUSTED_LENGTH | DM_CONFIG_TRUSTED_SHA256) != 0 {
            return Err(DM_INCOMPATIBLE_ABI);
        }
        let expected = DownloadExpectations {
            length: (expected.flags & DM_CONFIG_TRUSTED_LENGTH != 0)
                .then_some(expected.trusted_length),
            sha256: (expected.flags & DM_CONFIG_TRUSTED_SHA256 != 0)
                .then_some(expected.trusted_sha256),
        };
        // SAFETY: the remaining borrowed inputs and output are validated by add_request.
        unsafe {
            add_request(
                handle,
                (url, url_len),
                (destination, destination_len),
                Some(expected),
                out,
            )
        }
    })
}

unsafe fn add_request(
    handle: u64,
    url: (*const u8, u64),
    destination: (*const u8, u64),
    expectations: Option<DownloadExpectations>,
    out: *mut i64,
) -> Result<()> {
    check_buffer(out, 1)?;
    let manager = registry::get(handle)?;
    // SAFETY: the caller lends these ranges for the call; Rust copies before dispatch.
    let (url, destination) =
        unsafe { (string(url.0, url.1)?, string(destination.0, destination.1)?) };
    let id = match expectations {
        Some(expected) => wait(manager.core.add_with_expectations(
            url,
            PathBuf::from(destination),
            expected,
        ))?,
        None => wait(manager.core.add(url, PathBuf::from(destination)))?,
    };
    // SAFETY: out points to one writable scalar for this call.
    unsafe { out.write(id.number()) };
    Ok(())
}

fn id(value: i64) -> Result<DownloadId> {
    DownloadId::from_number(value).ok_or(DM_INVALID_ARGUMENT)
}

macro_rules! command {
    ($($method:ident),* $(,)?) => {
        $(pub(super) unsafe fn $method(handle: u64, number: i64) -> u32 {
            status(|| {
                let manager = registry::get(handle)?;
                wait(manager.core.$method(id(number)?))?;
                Ok(())
            })
        })*
    };
}
command!(start, pause, resume, cancel);

struct Outputs {
    records: *mut DmSnapshotV1,
    record_capacity: u64,
    paths: *mut u8,
    path_capacity: u64,
    records_required: Option<*mut u64>,
    paths_required: *mut u64,
}

impl Outputs {
    fn validate(&self) -> Result<()> {
        check_buffer(self.records, self.record_capacity)?;
        check_buffer(self.paths, self.path_capacity)?;
        check_buffer(self.paths_required, 1)?;
        if let Some(count) = self.records_required {
            check_buffer(count, 1)?;
        }
        Ok(())
    }

    unsafe fn copy(&self, snapshots: &[Snapshot]) -> Result<()> {
        let count = u64::try_from(snapshots.len()).map_err(|_| DM_INTERNAL)?;
        let path_bytes = snapshots
            .iter()
            .try_fold(0u64, |total, snapshot| {
                total.checked_add(snapshot.destination.as_os_str().as_encoded_bytes().len() as u64)
            })
            .ok_or(DM_INTERNAL)?;
        // SAFETY: the required counts were validated and are writable disjoint scalars.
        unsafe {
            self.paths_required.write(path_bytes);
            if let Some(required) = self.records_required {
                required.write(count);
            }
        }
        if count > self.record_capacity || path_bytes > self.path_capacity {
            return Err(DM_BUFFER_TOO_SMALL);
        }

        let mut offset = 0usize;
        for (index, snapshot) in snapshots.iter().enumerate() {
            let path = snapshot.destination.as_os_str().as_encoded_bytes();
            let record = record(snapshot, offset as u64, path.len() as u64);
            // SAFETY: capacities cover the data and records, and the caller supplies
            // mutually disjoint writable buffers. Skip the copy for a null empty arena.
            unsafe {
                self.records.add(index).write(record);
                if !path.is_empty() {
                    ptr::copy_nonoverlapping(path.as_ptr(), self.paths.add(offset), path.len());
                }
            }
            offset = offset.checked_add(path.len()).ok_or(DM_INTERNAL)?;
        }
        Ok(())
    }
}

pub(super) unsafe fn snapshot(
    handle: u64,
    number: i64,
    out: *mut DmSnapshotV1,
    paths: *mut u8,
    path_capacity: u64,
    paths_required: *mut u64,
) -> u32 {
    status(|| {
        let output = Outputs {
            records: out,
            record_capacity: 1,
            paths,
            path_capacity,
            records_required: None,
            paths_required,
        };
        output.validate()?;
        let manager = registry::get(handle)?;
        let snapshot = wait(manager.core.snapshot(id(number)?))?;
        // SAFETY: the caller supplies the writable buffers represented by output.
        unsafe { output.copy(slice::from_ref(&snapshot)) }
    })
}

pub(super) unsafe fn list(
    handle: u64,
    records: *mut DmSnapshotV1,
    record_capacity: u64,
    paths: *mut u8,
    path_capacity: u64,
    records_required: *mut u64,
    paths_required: *mut u64,
) -> u32 {
    status(|| {
        let output = Outputs {
            records,
            record_capacity,
            paths,
            path_capacity,
            records_required: Some(records_required),
            paths_required,
        };
        output.validate()?;
        let manager = registry::get(handle)?;
        let snapshots = wait(manager.core.list())?;
        // SAFETY: the caller supplies the writable buffers represented by output.
        unsafe { output.copy(&snapshots) }
    })
}

pub(super) unsafe fn shutdown(handle: u64) -> u32 {
    status(|| {
        let manager = registry::get(handle)?;
        let mut result = manager.shutdown_result.lock().map_err(|_| DM_INTERNAL)?;
        let code = *result.get_or_insert_with(|| status(|| wait(manager.core.shutdown())));
        if code == DM_OK { Ok(()) } else { Err(code) }
    })
}

pub(super) unsafe fn release(handle: u64) -> u32 {
    status(|| registry::release(handle))
}
