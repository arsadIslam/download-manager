#!/bin/sh
set -eu

test_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
migration="$test_dir/../core/migrations/0001_download_queue.sql"
sqlite_bin=${SQLITE_BIN:-/usr/bin/sqlite3}
scratch=$(mktemp -d)
trap 'rm -f "$scratch/queue.sqlite" "$scratch/queue.sqlite-journal" "$scratch/queue.sqlite-wal" "$scratch/queue.sqlite-shm" "$scratch/error" "$scratch/first" "$scratch/second"; rmdir "$scratch"' EXIT
database="$scratch/queue.sqlite"

sql() {
    {
        printf '%s\n' 'PRAGMA foreign_keys=ON;'
        if [ "$#" -gt 0 ]; then
            printf '%s\n' "$1"
        else
            cat
        fi
    } | "$sqlite_bin" -bail -batch -noheader "$database"
}

reject() {
    if sql "$1" 2>"$scratch/error"; then
        printf '%s\n' "Unexpected success: $1" >&2
        exit 1
    fi
    if ! grep -Fq "$2" "$scratch/error"; then
        cat "$scratch/error" >&2
        exit 1
    fi
}

migrate() {
    {
        printf '%s\n' 'BEGIN IMMEDIATE;'
        cat "$migration"
        printf '%s\n' 'PRAGMA user_version=1;'
        printf '%s\n' "$1"
    } | sql
}

migrate ROLLBACK
test "$(sql 'PRAGMA user_version; SELECT count(*) FROM sqlite_schema WHERE name = "downloads";')" = "$(printf '0\n0')"
migrate COMMIT
test "$(sql 'PRAGMA user_version;')" = 1

test "$(sql 'PRAGMA journal_mode=WAL;')" = wal
test "$(sql 'PRAGMA synchronous=FULL; PRAGMA synchronous;')" = 2

sql <<'SQL'
INSERT INTO downloads (
    source_url, destination_directory, destination_identity, destination_filename,
    trusted_length, state, created_at_ms, updated_at_ms
) VALUES ('https://example.invalid/payload', X'2f746d70', zeroblob(16),
    X'66696c65', 8, 'queued', 1, 1);
SQL

test "$(sql 'SELECT id || ":" || state || ":" || generation FROM downloads;')" = '1:queued:0'
reject 'UPDATE downloads SET state = "downloading" WHERE id = 1;' 'invalid lifecycle transition'
reject 'UPDATE downloads SET state = "connecting", generation = 2 WHERE id = 1;' 'invalid lifecycle transition'

sql <<'SQL'
BEGIN IMMEDIATE;
UPDATE downloads SET state = 'connecting', generation = generation + 1 WHERE id = 1;
INSERT INTO download_attempts (download_id, generation, stage_name, stage_identity,
    durable_sha256, expected_length)
    VALUES (1, 1, X'70617274', zeroblob(16), zeroblob(32), 8);
UPDATE downloads SET state = 'downloading' WHERE id = 1;
COMMIT;
UPDATE download_attempts SET received_bytes = 6, written_bytes = 5, durable_bytes = 4 WHERE download_id = 1;
SQL

reject 'INSERT INTO download_attempts (download_id, generation) VALUES (1, 2);' 'attempt requires a matching connecting download'
reject 'UPDATE download_attempts SET durable_bytes = 6 WHERE download_id = 1;' 'CHECK constraint failed'
reject 'UPDATE download_attempts SET durable_bytes = 3 WHERE download_id = 1;' 'invalid attempt or checkpoint update'
reject 'UPDATE download_attempts SET received_bytes = 2 WHERE download_id = 1;' 'CHECK constraint failed'
reject "UPDATE download_attempts SET stage_name = X'62' WHERE download_id = 1;" 'invalid attempt or checkpoint update'
reject 'UPDATE download_attempts SET durable_sha256 = randomblob(32) WHERE download_id = 1;' 'invalid attempt or checkpoint update'
reject 'UPDATE downloads SET state = "failed" WHERE id = 1;' 'CHECK constraint failed'

sql 'BEGIN; UPDATE download_attempts SET received_bytes = 8, written_bytes = 8, durable_bytes = 8; ROLLBACK;'
test "$(sql 'SELECT received_bytes || ":" || written_bytes || ":" || durable_bytes FROM download_attempts;')" = '6:5:4'
sql 'UPDATE downloads SET state = "verifying";'
reject 'UPDATE downloads SET state = "finalizing";' 'publication requires a verified attempt'
sql <<'SQL'
UPDATE download_attempts SET received_bytes = 8, written_bytes = 8, durable_bytes = 8,
    durable_sha256 = zeroblob(32), transport_complete = 1, verified_sha256 = zeroblob(32);
UPDATE downloads SET state = 'finalizing';
SQL
reject 'UPDATE downloads SET state = "cancelled";' 'invalid lifecycle transition'
sql "UPDATE downloads SET state = 'completed', published_destination = X'2f746d702f66696c65';"
test "$(sql 'SELECT id || ":" || state FROM downloads;')" = '1:completed'
reject 'UPDATE download_attempts SET received_bytes = 9 WHERE download_id = 1;' 'invalid attempt or checkpoint update'
sql <<'SQL'
INSERT INTO downloads (
    source_url, destination_directory, destination_identity, destination_filename,
    state, created_at_ms, updated_at_ms
) VALUES ('https://example.invalid/second', X'2f746d70', zeroblob(16), X'7365636f6e64',
    'queued', 2, 2);
SQL

start='UPDATE downloads SET state = "connecting", generation = generation + 1 WHERE id = 2 AND state = "queued" AND generation = 0;'
guarded_start() {
    sql ".timeout 2000
$start
SELECT changes();"
}
guarded_start >"$scratch/first" & first_pid=$!
guarded_start >"$scratch/second" & second_pid=$!
start_status=0
wait "$first_pid" || start_status=1
wait "$second_pid" || start_status=1
test "$start_status" = 0
test "$(sort "$scratch/first" "$scratch/second")" = "$(printf '0\n1')"
test "$(sql 'SELECT id || ":" || state || ":" || generation FROM downloads WHERE id = 2;')" = '2:connecting:1'
test "$(sql 'PRAGMA integrity_check;')" = ok
printf '%s\n' 'Queue migration, reopen, concurrent start guard and checkpoint constraints passed.'
