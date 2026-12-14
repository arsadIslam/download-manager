DROP TRIGGER downloads_guard_insert;
DROP TRIGGER downloads_guard_transition;
DROP TRIGGER downloads_guard_publication;
DROP TRIGGER attempts_guard_insert;
DROP TRIGGER attempts_guard_checkpoint;
DROP INDEX downloads_state_id;
ALTER TABLE download_attempts RENAME TO download_attempts_v1;
ALTER TABLE downloads RENAME TO downloads_v1;

CREATE TABLE downloads (
    id                    INTEGER PRIMARY KEY AUTOINCREMENT,
    source_url            TEXT NOT NULL CHECK (length(source_url) > 0),
    destination_directory BLOB NOT NULL CHECK (length(destination_directory) > 0),
    destination_identity  BLOB NOT NULL CHECK (length(destination_identity) = 16),
    destination_filename  BLOB NOT NULL CHECK (length(destination_filename) > 0),
    trusted_length        INTEGER CHECK (trusted_length >= 0),
    trusted_sha256        BLOB CHECK (length(trusted_sha256) = 32),
    state                 TEXT NOT NULL CHECK (state IN (
        'queued', 'connecting', 'downloading', 'pausing', 'paused',
        'verifying', 'finalizing', 'completed', 'failed', 'cancelled', 'retrying'
    )),
    generation            INTEGER NOT NULL DEFAULT 0 CHECK (generation >= 0),
    published_destination BLOB CHECK (length(published_destination) > 0),
    error_category        TEXT,
    retry_limit           INTEGER NOT NULL DEFAULT 3 CHECK (retry_limit BETWEEN 0 AND 4294967295),
    retry_count           INTEGER NOT NULL DEFAULT 0 CHECK (retry_count BETWEEN 0 AND retry_limit),
    retry_at_ms           INTEGER CHECK (retry_at_ms >= 0),
    restart_count         INTEGER NOT NULL DEFAULT 0 CHECK (restart_count BETWEEN 0 AND 1),
    created_at_ms         INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms         INTEGER NOT NULL CHECK (updated_at_ms >= created_at_ms),
    CHECK ((state = 'failed') = (error_category IS NOT NULL)),
    CHECK ((state = 'completed') = (published_destination IS NOT NULL)),
    CHECK (state NOT IN ('connecting', 'downloading', 'pausing', 'verifying', 'finalizing', 'completed')
        OR generation > 0),
    CHECK (state <> 'queued' OR generation = 0),
    CHECK (state <> 'retrying' OR (generation > 0 AND retry_at_ms IS NOT NULL))
) STRICT;

CREATE TABLE download_attempts (
    download_id    INTEGER NOT NULL REFERENCES downloads (id) ON DELETE RESTRICT,
    generation     INTEGER NOT NULL CHECK (generation > 0),
    stage_name     BLOB,
    stage_identity BLOB,
    reserved_bytes INTEGER NOT NULL DEFAULT 0 CHECK (reserved_bytes >= 0),
    effective_url  TEXT CHECK (length(effective_url) > 0),
    expected_length INTEGER CHECK (expected_length >= 0),
    etag           BLOB,
    last_modified  BLOB,
    request_context TEXT,
    base_bytes     INTEGER NOT NULL DEFAULT 0 CHECK (base_bytes >= 0),
    received_bytes INTEGER NOT NULL DEFAULT 0 CHECK (received_bytes >= 0),
    written_bytes  INTEGER NOT NULL DEFAULT 0 CHECK (written_bytes BETWEEN 0 AND received_bytes),
    durable_bytes  INTEGER NOT NULL DEFAULT 0 CHECK (durable_bytes BETWEEN 0 AND written_bytes),
    durable_sha256 BLOB,
    transport_complete INTEGER NOT NULL DEFAULT 0 CHECK (transport_complete IN (0, 1)),
    verified_sha256 BLOB CHECK (length(verified_sha256) = 32),
    PRIMARY KEY (download_id, generation),
    CHECK (base_bytes <= durable_bytes),
    CHECK (expected_length IS NULL OR written_bytes <= expected_length),
    CHECK (transport_complete = 0 OR (durable_sha256 IS NOT NULL
        AND received_bytes = written_bytes AND written_bytes = durable_bytes
        AND (expected_length IS NULL OR durable_bytes = expected_length))),
    CHECK (verified_sha256 IS NULL OR (transport_complete = 1 AND verified_sha256 = durable_sha256)),
    CHECK (
        (stage_name IS NULL AND stage_identity IS NULL AND durable_sha256 IS NULL AND written_bytes = 0)
        OR (stage_name IS NOT NULL AND length(stage_name) > 0
            AND stage_identity IS NOT NULL AND length(stage_identity) = 16
            AND durable_sha256 IS NOT NULL AND length(durable_sha256) = 32)
    )
) STRICT, WITHOUT ROWID;

INSERT INTO downloads (id, source_url, destination_directory, destination_identity, destination_filename,
    trusted_length, trusted_sha256, state, generation, published_destination, error_category, created_at_ms, updated_at_ms)
SELECT id, source_url, destination_directory, destination_identity, destination_filename,
    trusted_length, trusted_sha256, state, generation, published_destination, error_category, created_at_ms, updated_at_ms
FROM downloads_v1;

UPDATE sqlite_sequence
SET seq = max(seq, coalesce((SELECT seq FROM sqlite_sequence WHERE name = 'downloads_v1'), 0))
WHERE name = 'downloads';
INSERT INTO sqlite_sequence(name, seq)
SELECT 'downloads', seq FROM sqlite_sequence
WHERE name = 'downloads_v1' AND NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'downloads');

INSERT INTO download_attempts (download_id, generation, stage_name, stage_identity, reserved_bytes,
    effective_url, expected_length, etag, last_modified, received_bytes, written_bytes, durable_bytes,
    durable_sha256, transport_complete, verified_sha256)
SELECT download_id, generation, stage_name, stage_identity, reserved_bytes, effective_url, expected_length,
    etag, last_modified, received_bytes, written_bytes, durable_bytes, durable_sha256, transport_complete,
    verified_sha256 FROM download_attempts_v1;

DROP TABLE download_attempts_v1;
DROP TABLE downloads_v1;

CREATE INDEX downloads_state_id ON downloads (state, id);

CREATE TRIGGER downloads_guard_insert
BEFORE INSERT ON downloads
WHEN NEW.state <> 'queued' OR NEW.generation <> 0
BEGIN
    SELECT RAISE(ABORT, 'new download must be queued');
END;

CREATE TRIGGER downloads_guard_transition
BEFORE UPDATE OF state, generation ON downloads
WHEN NOT (
    (NEW.state = OLD.state AND NEW.generation = OLD.generation)
    OR (OLD.state IN ('queued','paused','retrying','connecting','downloading')
        AND NEW.state = 'connecting' AND NEW.generation = OLD.generation + 1)
    OR (NEW.generation = OLD.generation AND (
        (OLD.state = 'queued' AND NEW.state IN ('paused', 'cancelled', 'failed'))
        OR (OLD.state = 'connecting' AND NEW.state IN ('downloading', 'pausing', 'failed', 'cancelled', 'retrying'))
        OR (OLD.state = 'downloading' AND NEW.state IN ('pausing', 'verifying', 'failed', 'cancelled', 'retrying'))
        OR (OLD.state = 'pausing' AND NEW.state IN ('paused', 'failed', 'cancelled'))
        OR (OLD.state = 'paused' AND NEW.state IN ('cancelled', 'failed', 'retrying'))
        OR (OLD.state = 'retrying' AND NEW.state IN ('paused', 'cancelled', 'failed'))
        OR (OLD.state = 'verifying' AND NEW.state IN ('pausing', 'finalizing', 'failed', 'cancelled'))
        OR (OLD.state = 'finalizing' AND NEW.state IN ('completed', 'failed'))
    ))
)
BEGIN
    SELECT RAISE(ABORT, 'invalid lifecycle transition');
END;

CREATE TRIGGER downloads_guard_publication
BEFORE UPDATE OF state ON downloads
WHEN NEW.state IN ('finalizing', 'completed') AND NOT EXISTS (
    SELECT 1 FROM download_attempts
    WHERE download_id = NEW.id AND generation = NEW.generation AND verified_sha256 IS NOT NULL
        AND (NEW.trusted_length IS NULL OR NEW.trusted_length = durable_bytes)
        AND (NEW.trusted_sha256 IS NULL OR NEW.trusted_sha256 = verified_sha256)
)
BEGIN
    SELECT RAISE(ABORT, 'publication requires a verified attempt');
END;

CREATE TRIGGER attempts_guard_insert
BEFORE INSERT ON download_attempts
WHEN NOT EXISTS (
    SELECT 1 FROM downloads
    WHERE id = NEW.download_id AND generation = NEW.generation AND state = 'connecting'
)
BEGIN
    SELECT RAISE(ABORT, 'attempt requires a matching connecting download');
END;

CREATE TRIGGER attempts_guard_checkpoint
BEFORE UPDATE OF download_id,generation,stage_name,stage_identity,effective_url,expected_length,
    etag,last_modified,request_context,base_bytes,received_bytes,written_bytes,durable_bytes,durable_sha256,
    transport_complete,verified_sha256 ON download_attempts
WHEN OLD.download_id <> NEW.download_id OR OLD.generation <> NEW.generation
    OR NOT EXISTS (
        SELECT 1 FROM downloads
        WHERE id = OLD.download_id AND generation = OLD.generation
            AND state IN ('connecting', 'downloading', 'pausing', 'verifying')
    )
    OR NEW.durable_bytes < OLD.durable_bytes OR NEW.base_bytes <> OLD.base_bytes
    OR (OLD.stage_identity IS NOT NULL AND
        (NEW.stage_name IS NOT OLD.stage_name OR NEW.stage_identity IS NOT OLD.stage_identity))
    OR (OLD.durable_sha256 IS NOT NULL AND NEW.durable_bytes = OLD.durable_bytes
        AND NEW.durable_sha256 IS NOT OLD.durable_sha256)
BEGIN
    SELECT RAISE(ABORT, 'invalid attempt or checkpoint update');
END;
