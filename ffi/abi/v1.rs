abi! {
    constants {
        DM_ABI_VERSION = 0x00010001;
        DM_OK = 0;
        DM_INVALID_ARGUMENT = 1;
        DM_INVALID_UTF8 = 2;
        DM_INVALID_HANDLE = 3;
        DM_BUFFER_TOO_SMALL = 4;
        DM_INCOMPATIBLE_ABI = 5;
        DM_PANIC = 6;
        DM_INTERNAL = 7;
        DM_CLOSED = 10;
        DM_ALREADY_OPEN = 11;
        DM_PRIVATE_STORE = 12;
        DM_SCHEMA_VERSION = 13;
        DM_DATABASE = 14;
        DM_UNKNOWN_DOWNLOAD = 15;
        DM_INVALID_STATE = 16;
        DM_DESTINATION_CLAIMED = 17;
        DM_RETRY_DEFERRED = 18;
        DM_RETRY_DEADLINE_UNKNOWN = 19;
        DM_TOO_LATE = 20;
        DM_STALE_ATTEMPT = 21;
        DM_CAPACITY = 22;
        DM_WORKER = 23;
        DM_CONFIGURATION = 24;
        DM_HTTP = 25;
        DM_TIMEOUT = 26;
        DM_NETWORK = 27;
        DM_INTEGRITY = 28;
        DM_DESTINATION_CONFLICT = 29;
        DM_PUBLICATION_UNCERTAIN = 30;
        DM_STORAGE = 31;
        DM_STAGING_CHANGED = 32;
        DM_REPRESENTATION_CHANGED = 33;
        DM_PUBLICATION_SYNC_PENDING = 34;
        DM_PUBLICATION_CLEANUP_UNCERTAIN = 35;

        DM_QUEUED = 1;
        DM_CONNECTING = 2;
        DM_DOWNLOADING = 3;
        DM_PAUSING = 4;
        DM_PAUSED = 5;
        DM_RETRYING = 6;
        DM_VERIFYING = 7;
        DM_FINALIZING = 8;
        DM_COMPLETED = 9;
        DM_FAILED = 10;
        DM_CANCELLED = 11;

        DM_CONFIG_TRUSTED_LENGTH = 1;
        DM_CONFIG_TRUSTED_SHA256 = 2;

        DM_HAS_TOTAL = 1;
        DM_HAS_SPEED = 2;
        DM_HAS_ETA = 4;
        DM_HAS_RETRY_DEADLINE = 8;
        DM_RETRY_DEADLINE_UNVERIFIED = 16;
    }
    records {
        DmConfigV1 => dm_config_v1 {
            size: u32,
            flags: u32,
            max_bytes: u64,
            max_staging_bytes: u64,
            checkpoint_bytes: u64,
            checkpoint_interval_ms: u64,
            connect_timeout_ms: u64,
            header_timeout_ms: u64,
            no_progress_timeout_ms: u64,
            retry_base_ms: u64,
            retry_max_ms: u64,
            trusted_length: u64,
            max_redirects: u32,
            max_retries: u32,
            trusted_sha256: [u8; 32],
        }
        DmExpectationsV1 => dm_expectations_v1 {
            size: u32,
            flags: u32,
            trusted_length: u64,
            trusted_sha256: [u8; 32],
        }
        DmSnapshotV1 => dm_snapshot_v1 {
            id: i64,
            generation: i64,
            received_bytes: u64,
            written_bytes: u64,
            durable_bytes: u64,
            initial_durable_bytes: u64,
            newly_received_bytes: u64,
            expected_length: u64,
            bytes_per_second: f64,
            eta_ms: u64,
            retry_at_ms: i64,
            created_at_ms: i64,
            updated_at_ms: i64,
            destination_offset: u64,
            destination_length: u64,
            state: u32,
            flags: u32,
            retry_count: u32,
            error_code: u32,
            publication_warning: u32,
            reserved: u32,
        }
    }
    functions {
        dm_v1_abi_version() = abi_version;
        dm_v1_config_init(out: *mut DmConfigV1) = config_init;
        dm_v1_open(path: *const u8, path_len: u64, config: *const DmConfigV1,
                   trusted_root_pem: *const u8, pem_len: u64, out: *mut u64) = open;
        dm_v1_add(handle: u64, url: *const u8, url_len: u64,
                  destination: *const u8, destination_len: u64, out: *mut i64) = add;
        dm_v1_add_with_expectations(handle: u64, url: *const u8, url_len: u64,
                  destination: *const u8, destination_len: u64,
                  expectations: *const DmExpectationsV1, out: *mut i64) = add_with_expectations;
        dm_v1_start(handle: u64, id: i64) = start;
        dm_v1_pause(handle: u64, id: i64) = pause;
        dm_v1_resume(handle: u64, id: i64) = resume;
        dm_v1_cancel(handle: u64, id: i64) = cancel;
        dm_v1_snapshot(handle: u64, id: i64, out: *mut DmSnapshotV1,
                       paths: *mut u8, path_capacity: u64, paths_required: *mut u64) = snapshot;
        dm_v1_list(handle: u64, records: *mut DmSnapshotV1, record_capacity: u64,
                   paths: *mut u8, path_capacity: u64, records_required: *mut u64,
                   paths_required: *mut u64) = list;
        dm_v1_shutdown(handle: u64) = shutdown;
        dm_v1_release(handle: u64) = release;
    }
}
