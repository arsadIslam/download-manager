// The test-owned buffers below remain valid and disjoint for all raw calls.
use super::*;
use download_manager_core::{DownloadId, DownloadState, ManagerError, Snapshot};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::{
    Barrier,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

struct Queue {
    root: PathBuf,
    store: String,
    destination: String,
}

impl Queue {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let parent = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/ffi-rust-tests");
        std::fs::create_dir_all(&parent).unwrap();
        let root = loop {
            let root = parent.join(format!(
                "{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&root) {
                Ok(()) => break root,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("failed to create temporary fixture: {error}"),
            }
        }
        .canonicalize()
        .unwrap();
        let store = root.join("store").into_os_string().into_string().unwrap();
        let destination = root.join("payload").into_os_string().into_string().unwrap();
        Self {
            root,
            store,
            destination,
        }
    }

    fn open(&self) -> u64 {
        let mut handle = 0;
        assert_eq!(
            unsafe {
                dm_v1_open(
                    self.store.as_ptr(),
                    self.store.len() as u64,
                    null(),
                    null(),
                    0,
                    &mut handle,
                )
            },
            DM_OK
        );
        assert_ne!(handle, 0);
        handle
    }

    fn add(&self, handle: u64) -> i64 {
        let mut id = 0;
        assert_eq!(
            self.add_url(
                handle,
                b"https://example.invalid/file?signature=private",
                &mut id
            ),
            DM_OK
        );
        assert!(id > 0);
        id
    }

    fn add_url(&self, handle: u64, url: &[u8], out: *mut i64) -> u32 {
        unsafe {
            dm_v1_add(
                handle,
                url.as_ptr(),
                url.len() as u64,
                self.destination.as_ptr(),
                self.destination.len() as u64,
                out,
            )
        }
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn version_layout_and_defaults_are_stable() {
    use std::mem::{align_of, offset_of};
    unsafe {
        assert_eq!(dm_v1_abi_version() >> 16, 1);
        assert_eq!(dm_v1_abi_version(), DM_ABI_VERSION);
        assert_eq!(
            (size_of::<DmConfigV1>(), align_of::<DmConfigV1>()),
            (128, 8)
        );
        assert_eq!(
            (size_of::<DmSnapshotV1>(), align_of::<DmSnapshotV1>()),
            (144, 8)
        );
        assert_eq!(offset_of!(DmConfigV1, trusted_sha256), 96);
        assert_eq!(offset_of!(DmSnapshotV1, destination_offset), 104);
        assert_eq!(offset_of!(DmSnapshotV1, state), 120);
        let mut config = DmConfigV1::default();
        assert_eq!(dm_v1_config_init(&mut config), DM_OK);
        assert_eq!((config.size, config.flags), (128, 0));
        assert_eq!(
            config.max_bytes,
            download_manager_core::ManagerConfig::default()
                .transfer
                .max_bytes
        );
    }
}

#[test]
fn invalid_handles_and_retired_generations_are_rejected() {
    let queue = Queue::new();
    let first = queue.open();
    unsafe {
        assert_eq!(dm_v1_start(0, 1), DM_INVALID_HANDLE);
        assert_eq!(dm_v1_release(u64::MAX), DM_INVALID_HANDLE);
        assert_eq!(dm_v1_shutdown(first), DM_OK);
        assert_eq!(dm_v1_shutdown(first), DM_OK);
        assert_eq!(dm_v1_release(first), DM_OK);
        assert_eq!(dm_v1_release(first), DM_INVALID_HANDLE);
    }
    let next = queue.open();
    assert_ne!(first, next);
    unsafe {
        assert_eq!(dm_v1_shutdown(first), DM_INVALID_HANDLE);
        assert_eq!(dm_v1_pause(first, 1), DM_INVALID_HANDLE);
        assert_eq!(dm_v1_shutdown(next), DM_OK);
        assert_eq!(dm_v1_release(next), DM_OK);
    }
}

#[test]
fn null_utf8_and_config_checks_leave_outputs_untouched() {
    let queue = Queue::new();
    let handle = queue.open();
    let mut value = 19;
    let unsupported = 8u32;
    unsafe {
        assert_eq!(
            dm_v1_open(null(), 6, null(), null(), 0, &mut value),
            DM_INVALID_ARGUMENT
        );
        assert_eq!(
            dm_v1_open(
                b"abc".as_ptr(),
                3,
                (&unsupported as *const u32).cast(),
                null(),
                0,
                &mut value
            ),
            DM_INCOMPATIBLE_ABI
        );
        assert_eq!(
            dm_v1_open(b"abc".as_ptr(), 3, null(), null(), 1, &mut value),
            DM_INVALID_ARGUMENT
        );
        assert_eq!(
            dm_v1_open(b"\xff".as_ptr(), 1, null(), null(), 0, &mut value),
            DM_INVALID_UTF8
        );
        assert_eq!(dm_v1_config_init(null_mut()), DM_INVALID_ARGUMENT);
        assert_eq!(dm_v1_start(handle, -1), DM_INVALID_ARGUMENT);
        assert_eq!(
            dm_v1_add(handle, null(), 1, null(), 0, null_mut()),
            DM_INVALID_ARGUMENT
        );
    }
    assert_eq!(value, 19);
    let mut id = 17;
    assert_eq!(
        queue.add_url(handle, b"https://example.invalid\0hidden", &mut id),
        DM_INVALID_ARGUMENT
    );
    assert_eq!(queue.add_url(handle, b"\xff", &mut id), DM_INVALID_UTF8);
    assert_eq!(id, 17);
    unsafe {
        assert_eq!(dm_v1_shutdown(handle), DM_OK);
        assert_eq!(dm_v1_release(handle), DM_OK);
    }
}

#[test]
fn snapshot_buffers_are_all_or_nothing_and_paths_are_caller_owned() {
    let queue = Queue::new();
    let handle = queue.open();
    let id = queue.add(handle);
    let mut row = DmSnapshotV1 {
        state: 999,
        ..Default::default()
    };
    let mut paths = [0xa5u8; 1];
    let (mut count, mut length) = (0, 0);
    unsafe {
        assert_eq!(
            dm_v1_list(
                handle,
                &mut row,
                1,
                paths.as_mut_ptr(),
                1,
                &mut count,
                &mut length
            ),
            DM_BUFFER_TOO_SMALL
        );
        assert_eq!((count, length), (1, queue.destination.len() as u64));
        assert_eq!((row.state, paths[0]), (999, 0xa5));
        assert_eq!(
            dm_v1_snapshot(handle, id, &mut row, null_mut(), 0, &mut length),
            DM_BUFFER_TOO_SMALL
        );
        assert_eq!(row.state, 999);
        let mut bytes = vec![0; length as usize];
        assert_eq!(
            dm_v1_snapshot(
                handle,
                id,
                &mut row,
                bytes.as_mut_ptr(),
                length,
                &mut length
            ),
            DM_OK
        );
        assert_eq!(
            (
                row.id,
                row.state,
                row.flags,
                row.destination_offset,
                row.destination_length
            ),
            (id, DM_QUEUED, 0, 0, length)
        );
        assert_eq!(bytes, queue.destination.as_bytes());
        assert_eq!(dm_v1_pause(handle, id), DM_OK);
        assert_eq!(dm_v1_shutdown(handle), DM_OK);
        assert_eq!(dm_v1_release(handle), DM_OK);
        assert_eq!(bytes, queue.destination.as_bytes());
    }
    let reopened = queue.open();
    unsafe {
        let mut bytes = vec![0; length as usize];
        assert_eq!(
            dm_v1_list(
                reopened,
                &mut row,
                1,
                bytes.as_mut_ptr(),
                length,
                &mut count,
                &mut length
            ),
            DM_OK
        );
        assert_eq!((row.id, row.state), (id, DM_PAUSED));
        assert_eq!(dm_v1_cancel(reopened, id), DM_OK);
        assert_eq!(dm_v1_shutdown(reopened), DM_OK);
        assert_eq!(dm_v1_release(reopened), DM_OK);
    }
}

#[test]
fn snapshot_keeps_distinct_progress_and_optional_zero_values() {
    let snapshot = Snapshot {
        id: DownloadId::from_number(2).unwrap(),
        state: DownloadState::Finalizing,
        generation: 3,
        destination: PathBuf::from("/fixture"),
        received_bytes: 10,
        written_bytes: 7,
        durable_bytes: 4,
        initial_durable_bytes: 4,
        newly_received_bytes: 6,
        retry_count: 2,
        retry_at_ms: Some(42),
        retry_deadline_unknown: true,
        expected_length: Some(0),
        bytes_per_second: Some(0.0),
        eta: Some(Duration::ZERO),
        created_at_ms: 1,
        updated_at_ms: 2,
        error_category: None,
        publication_warning: Some("publication_sync_pending".into()),
    };
    let row = api::record(&snapshot, 11, 8);
    assert_eq!(
        row.flags,
        DM_HAS_TOTAL
            | DM_HAS_SPEED
            | DM_HAS_ETA
            | DM_HAS_RETRY_DEADLINE
            | DM_RETRY_DEADLINE_UNVERIFIED
    );
    assert_eq!(row.state, DM_FINALIZING);
    assert_eq!(
        (row.received_bytes, row.written_bytes, row.durable_bytes),
        (10, 7, 4)
    );
    assert_eq!(
        (row.initial_durable_bytes, row.newly_received_bytes),
        (4, 6)
    );
    assert_eq!(
        (row.expected_length, row.eta_ms, row.bytes_per_second),
        (0, 0, 0.0)
    );
    assert_eq!(row.publication_warning, DM_PUBLICATION_SYNC_PENDING);
}

#[test]
fn exported_operation_keeps_ownership_during_concurrent_release() {
    let queue = Queue::new();
    let handle = queue.open();
    let id = queue.add(handle);
    let manager = registry::get(handle).unwrap();
    let start = Barrier::new(2);
    std::thread::scope(|scope| {
        // Hold shutdown's serialization lock and wait until the exported call owns
        // its reference. It then cannot finish before release invalidates the token.
        let held = manager.shutdown_result.lock().unwrap();
        let caller = scope.spawn(|| {
            start.wait();
            unsafe { dm_v1_shutdown(handle) }
        });
        start.wait();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::sync::Arc::strong_count(&manager) < 3 {
            assert!(
                std::time::Instant::now() < deadline,
                "shutdown did not retain the manager"
            );
            std::thread::yield_now();
        }
        unsafe {
            assert_eq!(dm_v1_release(handle), DM_OK);
            assert_eq!(dm_v1_cancel(handle, id), DM_INVALID_HANDLE);
        }
        drop(held);
        assert_eq!(caller.join().unwrap(), DM_OK);
    });
    let reopened = queue.open();
    unsafe {
        assert_eq!(dm_v1_shutdown(reopened), DM_OK);
        assert_eq!(dm_v1_release(reopened), DM_OK);
    }
}

#[test]
fn exported_guard_contains_panics_and_mapping_is_numeric() {
    let queue = Queue::new();
    let handle = queue.open();
    let id = queue.add(handle);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    // A nested block_on panics inside the exported call. It cannot escape C.
    let code = runtime.block_on(async { unsafe { dm_v1_pause(handle, id) } });
    assert_eq!(code, DM_PANIC);
    let mut out = -1;
    let secret = b"file://user:secret@example.invalid/file?signature=private";
    assert_eq!(queue.add_url(handle, secret, &mut out), DM_CONFIGURATION);
    assert_eq!(out, -1);
    assert_eq!(api::manager_error(ManagerError::TooLate), DM_TOO_LATE);
    assert_eq!(
        api::manager_error(ManagerError::RetryDeferred),
        DM_RETRY_DEFERRED
    );
    unsafe {
        assert_eq!(dm_v1_pause(handle, id), DM_OK);
        assert_eq!(dm_v1_start(handle, id), DM_INVALID_STATE);
        assert_eq!(dm_v1_cancel(handle, id + 1), DM_UNKNOWN_DOWNLOAD);
        assert_eq!(dm_v1_shutdown(handle), DM_OK);
        assert_eq!(dm_v1_release(handle), DM_OK);
    }
}

#[test]
fn concurrent_abi_commands_and_shutdown_use_one_core_queue() {
    let queue = Queue::new();
    let handle = queue.open();
    let start = Barrier::new(5);
    let mut ids = std::thread::scope(|scope| {
        let callers: Vec<_> = (0..4)
            .map(|number| {
                let path = queue.root.join(format!("destination-{number}"));
                let start = &start;
                scope.spawn(move || {
                    let path = path.as_os_str().as_encoded_bytes();
                    let url = b"https://example.invalid/parallel";
                    let mut id = 0;
                    start.wait();
                    assert_eq!(
                        unsafe {
                            dm_v1_add(
                                handle,
                                url.as_ptr(),
                                url.len() as u64,
                                path.as_ptr(),
                                path.len() as u64,
                                &mut id,
                            )
                        },
                        DM_OK,
                    );
                    id
                })
            })
            .collect();
        start.wait();
        callers
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect::<Vec<_>>()
    });
    ids.sort_unstable();
    assert_eq!(ids, [1, 2, 3, 4]);
    std::thread::scope(|scope| {
        let first = scope.spawn(|| unsafe { dm_v1_shutdown(handle) });
        let second = scope.spawn(|| unsafe { dm_v1_shutdown(handle) });
        assert_eq!(first.join().unwrap(), DM_OK);
        assert_eq!(second.join().unwrap(), DM_OK);
    });
    assert_eq!(unsafe { dm_v1_release(handle) }, DM_OK);
}

#[test]
fn per_download_expectations_preserve_legacy_defaults_and_accept_known_zero() {
    let queue = Queue::new();
    let url = b"https://example.invalid/expected";
    let destination = queue.destination.as_bytes();
    let mut handle = 0;
    // All records and byte ranges are test-owned and valid for the calls.
    unsafe {
        let mut config = DmConfigV1::default();
        assert_eq!(dm_v1_config_init(&mut config), DM_OK);
        config.flags = DM_CONFIG_TRUSTED_LENGTH;
        config.trusted_length = 5;
        assert_eq!(
            dm_v1_open(
                queue.store.as_ptr(),
                queue.store.len() as u64,
                &config,
                null(),
                0,
                &mut handle
            ),
            DM_OK
        );
        let default_id = queue.add(handle);
        let mut expected = DmExpectationsV1 {
            size: size_of::<DmExpectationsV1>() as u32,
            ..Default::default()
        };
        let add = |record: &DmExpectationsV1| {
            let mut id = -1;
            let status = dm_v1_add_with_expectations(
                handle,
                url.as_ptr(),
                url.len() as u64,
                destination.as_ptr(),
                destination.len() as u64,
                record,
                &mut id,
            );
            (status, id)
        };
        let (status, absent_id) = add(&expected);
        assert_eq!(status, DM_OK);
        expected.flags = DM_CONFIG_TRUSTED_LENGTH | DM_CONFIG_TRUSTED_SHA256;
        expected.trusted_sha256 = [0x42; 32];
        let (status, zero_id) = add(&expected);
        assert_eq!(status, DM_OK);
        expected.trusted_length = u64::MAX;
        assert_eq!(add(&expected), (DM_CAPACITY, -1));
        expected.size = 0;
        assert_eq!(add(&expected), (DM_INCOMPATIBLE_ABI, -1));

        let mut paths = vec![0; queue.destination.len()];
        let mut row = DmSnapshotV1::default();
        let mut required = 0;
        for (id, total) in [(default_id, Some(5)), (absent_id, None), (zero_id, Some(0))] {
            assert_eq!(
                dm_v1_snapshot(
                    handle,
                    id,
                    &mut row,
                    paths.as_mut_ptr(),
                    paths.len() as u64,
                    &mut required
                ),
                DM_OK
            );
            assert_eq!(
                (row.flags & DM_HAS_TOTAL != 0).then_some(row.expected_length),
                total
            );
        }
        assert_eq!(dm_v1_shutdown(handle), DM_OK);
        assert_eq!(dm_v1_release(handle), DM_OK);
    }
}
