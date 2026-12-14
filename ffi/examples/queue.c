#define _POSIX_C_SOURCE 200809L
#include "download_manager_v1.h"
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

_Static_assert(sizeof(dm_config_v1) == 128 && _Alignof(dm_config_v1) == 8, "config ABI");
_Static_assert(sizeof(dm_expectations_v1) == 48 && _Alignof(dm_expectations_v1) == 8, "expectations ABI");
_Static_assert(sizeof(dm_snapshot_v1) == 144 && _Alignof(dm_snapshot_v1) == 8, "snapshot ABI");
_Static_assert(offsetof(dm_config_v1, trusted_sha256) == 96, "digest ABI");
_Static_assert(offsetof(dm_snapshot_v1, destination_offset) == 104, "path ABI");
_Static_assert(offsetof(dm_snapshot_v1, state) == 120, "state ABI");

static void require(int condition, const char *message) {
    if (!condition) {
        fprintf(stderr, "C consumer: %s\n", message);
        exit(1);
    }
}

static void status(uint32_t actual, uint32_t expected) {
    if (actual != expected) {
        fprintf(stderr, "C consumer: expected status %u, received %u\n", expected, actual);
        exit(1);
    }
}

static uint64_t open_queue(const char *path) {
    dm_config_v1 config;
    status(dm_v1_config_init(&config), DM_OK);
    config.checkpoint_bytes = 1;
    config.max_retries = 0;
    uint64_t handle = 0;
    status(dm_v1_open((const uint8_t *)path, strlen(path), &config, NULL, 0, &handle), DM_OK);
    return handle;
}

static int64_t add(uint64_t handle, const char *url, const char *path) {
    int64_t id = 0;
    status(dm_v1_add(handle, (const uint8_t *)url, strlen(url),
                     (const uint8_t *)path, strlen(path), &id), DM_OK);
    return id;
}

static dm_snapshot_v1 snapshot(uint64_t handle, int64_t id) {
    dm_snapshot_v1 result;
    uint64_t required = 0;
    status(dm_v1_snapshot(handle, id, &result, NULL, 0, &required), DM_BUFFER_TOO_SMALL);
    uint8_t *path = malloc(required);
    require(path != NULL, "path allocation failed");
    status(dm_v1_snapshot(handle, id, &result, path, required, &required), DM_OK);
    require(result.id == id && result.destination_offset == 0 && result.destination_length == required,
            "invalid snapshot");
    free(path);
    return result;
}

static void close_queue(uint64_t handle) {
    status(dm_v1_shutdown(handle), DM_OK);
    status(dm_v1_shutdown(handle), DM_OK);
    status(dm_v1_release(handle), DM_OK);
    status(dm_v1_release(handle), DM_INVALID_HANDLE);
}

static dm_snapshot_v1 wait_for(uint64_t handle, int64_t id, uint32_t state, uint64_t bytes) {
    struct timespec delay = { .tv_sec = 0, .tv_nsec = 25 * 1000 * 1000 };
    for (unsigned attempt = 0; attempt < 200; attempt++) {
        dm_snapshot_v1 row = snapshot(handle, id);
        require(row.state != DM_FAILED, "transfer failed");
        if (row.state == state && row.written_bytes >= bytes) {
            return row;
        }
        nanosleep(&delay, NULL);
    }
    require(0, "timed out waiting for fixture checkpoint");
    return (dm_snapshot_v1){0};
}

static void persistent_queue(const char *store, const char *destination) {
    uint64_t handle = open_queue(store);
    int64_t id = add(handle, "https://example.invalid/queued?token=fixture", destination);
    dm_snapshot_v1 queued = snapshot(handle, id);
    require(queued.state == DM_QUEUED && queued.flags == 0 && queued.durable_bytes == 0,
            "queued state or unknown values changed");
    status(dm_v1_pause(handle, id), DM_OK);
    close_queue(handle);

    handle = open_queue(store);
    uint64_t count = 0, length = 0;
    status(dm_v1_list(handle, NULL, 0, NULL, 0, &count, &length), DM_BUFFER_TOO_SMALL);
    require(count == 1 && length == strlen(destination), "restored queue size");
    dm_snapshot_v1 restored;
    uint8_t *paths = malloc(length);
    require(paths != NULL, "path allocation failed");
    status(dm_v1_list(handle, &restored, 1, paths, length, &count, &length), DM_OK);
    require(restored.id == id && restored.state == DM_PAUSED &&
            memcmp(paths, destination, length) == 0, "restored queue contents");
    free(paths);
    status(dm_v1_cancel(handle, id), DM_OK);
    require(snapshot(handle, id).state == DM_CANCELLED, "cancelled state");
    close_queue(handle);
    puts("C native queue and ABI layout passed");
}

static void transfer(const char *store, const char *destination, const char *resume_url, const char *cancel_url) {
    uint64_t handle = open_queue(store);
    int64_t id = add(handle, resume_url, destination);
    status(dm_v1_start(handle, id), DM_OK);
    dm_snapshot_v1 progress = wait_for(handle, id, DM_DOWNLOADING, 4);
    require(progress.received_bytes == 4 && progress.expected_length == 8, "initial progress");
    status(dm_v1_pause(handle, id), DM_OK);
    require(snapshot(handle, id).durable_bytes == 4, "pause checkpoint");
    close_queue(handle);

    handle = open_queue(store);
    require(snapshot(handle, id).state == DM_PAUSED, "pause restored");
    status(dm_v1_resume(handle, id), DM_OK);
    dm_snapshot_v1 completed = wait_for(handle, id, DM_COMPLETED, 8);
    require(completed.initial_durable_bytes == 4 && completed.newly_received_bytes == 4,
            "resumed progress");
    FILE *file = fopen(destination, "rb");
    char bytes[9];
    require(file && fread(bytes, 1, sizeof(bytes), file) == 8 &&
            memcmp(bytes, "fourteen", 8) == 0, "exact output");
    fclose(file);
    status(dm_v1_cancel(handle, id), DM_TOO_LATE);

    size_t length = strlen(destination) + sizeof(".cancelled");
    char *cancel_path = malloc(length);
    require(cancel_path != NULL, "cancel destination allocation failed");
    snprintf(cancel_path, length, "%s.cancelled", destination);
    int64_t cancelled = add(handle, cancel_url, cancel_path);
    status(dm_v1_start(handle, cancelled), DM_OK);
    wait_for(handle, cancelled, DM_DOWNLOADING, 4);
    status(dm_v1_cancel(handle, cancelled), DM_OK);
    require(snapshot(handle, cancelled).state == DM_CANCELLED, "active cancel");
    require(fopen(cancel_path, "rb") == NULL, "cancelled transfer published");
    free(cancel_path);
    close_queue(handle);
    puts("C managed transfer, pause/resume, cancellation and TooLate passed");
}

int main(int argc, char **argv) {
    require(argc == 3 || argc == 5, "usage: queue STORE DESTINATION [RESUME_URL CANCEL_URL]");
    require(dm_v1_abi_version() == DM_ABI_VERSION, "ABI version");
    if (argc == 3) {
        persistent_queue(argv[1], argv[2]);
    } else {
        transfer(argv[1], argv[2], argv[3], argv[4]);
    }
    return 0;
}
