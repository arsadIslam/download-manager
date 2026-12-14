/* Generated from ffi/abi/v1.rs. See docs/ffi.md for the calling contract. */
#ifndef DOWNLOAD_MANAGER_V1_H
#define DOWNLOAD_MANAGER_V1_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define DM_ABI_VERSION 0x00010001
#define DM_OK 0
#define DM_INVALID_ARGUMENT 1
#define DM_INVALID_UTF8 2
#define DM_INVALID_HANDLE 3
#define DM_BUFFER_TOO_SMALL 4
#define DM_INCOMPATIBLE_ABI 5
#define DM_PANIC 6
#define DM_INTERNAL 7
#define DM_CLOSED 10
#define DM_ALREADY_OPEN 11
#define DM_PRIVATE_STORE 12
#define DM_SCHEMA_VERSION 13
#define DM_DATABASE 14
#define DM_UNKNOWN_DOWNLOAD 15
#define DM_INVALID_STATE 16
#define DM_DESTINATION_CLAIMED 17
#define DM_RETRY_DEFERRED 18
#define DM_RETRY_DEADLINE_UNKNOWN 19
#define DM_TOO_LATE 20
#define DM_STALE_ATTEMPT 21
#define DM_CAPACITY 22
#define DM_WORKER 23
#define DM_CONFIGURATION 24
#define DM_HTTP 25
#define DM_TIMEOUT 26
#define DM_NETWORK 27
#define DM_INTEGRITY 28
#define DM_DESTINATION_CONFLICT 29
#define DM_PUBLICATION_UNCERTAIN 30
#define DM_STORAGE 31
#define DM_STAGING_CHANGED 32
#define DM_REPRESENTATION_CHANGED 33
#define DM_PUBLICATION_SYNC_PENDING 34
#define DM_PUBLICATION_CLEANUP_UNCERTAIN 35
#define DM_QUEUED 1
#define DM_CONNECTING 2
#define DM_DOWNLOADING 3
#define DM_PAUSING 4
#define DM_PAUSED 5
#define DM_RETRYING 6
#define DM_VERIFYING 7
#define DM_FINALIZING 8
#define DM_COMPLETED 9
#define DM_FAILED 10
#define DM_CANCELLED 11
#define DM_CONFIG_TRUSTED_LENGTH 1
#define DM_CONFIG_TRUSTED_SHA256 2
#define DM_HAS_TOTAL 1
#define DM_HAS_SPEED 2
#define DM_HAS_ETA 4
#define DM_HAS_RETRY_DEADLINE 8
#define DM_RETRY_DEADLINE_UNVERIFIED 16

typedef struct dm_config_v1 {
    uint32_t size;
    uint32_t flags;
    uint64_t max_bytes;
    uint64_t max_staging_bytes;
    uint64_t checkpoint_bytes;
    uint64_t checkpoint_interval_ms;
    uint64_t connect_timeout_ms;
    uint64_t header_timeout_ms;
    uint64_t no_progress_timeout_ms;
    uint64_t retry_base_ms;
    uint64_t retry_max_ms;
    uint64_t trusted_length;
    uint32_t max_redirects;
    uint32_t max_retries;
    uint8_t trusted_sha256[32];
} dm_config_v1;

typedef struct dm_expectations_v1 {
    uint32_t size;
    uint32_t flags;
    uint64_t trusted_length;
    uint8_t trusted_sha256[32];
} dm_expectations_v1;

typedef struct dm_snapshot_v1 {
    int64_t id;
    int64_t generation;
    uint64_t received_bytes;
    uint64_t written_bytes;
    uint64_t durable_bytes;
    uint64_t initial_durable_bytes;
    uint64_t newly_received_bytes;
    uint64_t expected_length;
    double bytes_per_second;
    uint64_t eta_ms;
    int64_t retry_at_ms;
    int64_t created_at_ms;
    int64_t updated_at_ms;
    uint64_t destination_offset;
    uint64_t destination_length;
    uint32_t state;
    uint32_t flags;
    uint32_t retry_count;
    uint32_t error_code;
    uint32_t publication_warning;
    uint32_t reserved;
} dm_snapshot_v1;

uint32_t dm_v1_abi_version(void);
uint32_t dm_v1_config_init(dm_config_v1 * out);
uint32_t dm_v1_open(const uint8_t * path, uint64_t path_len, const dm_config_v1 * config, const uint8_t * trusted_root_pem, uint64_t pem_len, uint64_t * out);
uint32_t dm_v1_add(uint64_t handle, const uint8_t * url, uint64_t url_len, const uint8_t * destination, uint64_t destination_len, int64_t * out);
uint32_t dm_v1_add_with_expectations(uint64_t handle, const uint8_t * url, uint64_t url_len, const uint8_t * destination, uint64_t destination_len, const dm_expectations_v1 * expectations, int64_t * out);
uint32_t dm_v1_start(uint64_t handle, int64_t id);
uint32_t dm_v1_pause(uint64_t handle, int64_t id);
uint32_t dm_v1_resume(uint64_t handle, int64_t id);
uint32_t dm_v1_cancel(uint64_t handle, int64_t id);
uint32_t dm_v1_snapshot(uint64_t handle, int64_t id, dm_snapshot_v1 * out, uint8_t * paths, uint64_t path_capacity, uint64_t * paths_required);
uint32_t dm_v1_list(uint64_t handle, dm_snapshot_v1 * records, uint64_t record_capacity, uint8_t * paths, uint64_t path_capacity, uint64_t * records_required, uint64_t * paths_required);
uint32_t dm_v1_shutdown(uint64_t handle);
uint32_t dm_v1_release(uint64_t handle);

#ifdef __cplusplus
}
#endif

#endif
