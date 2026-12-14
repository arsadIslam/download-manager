ALTER TABLE downloads ADD COLUMN retired_generation INTEGER
    CHECK (retired_generation > 0 AND retired_generation < generation);

ALTER TABLE downloads ADD COLUMN retry_deadline_unknown INTEGER NOT NULL DEFAULT 0
    CHECK (retry_deadline_unknown IN (0, 1));

-- Older engines could cap the server's hint before saving it. Preserve that
-- timestamp for inspection, but it cannot authorize another request.
UPDATE downloads SET retry_deadline_unknown = 1 WHERE retry_at_ms IS NOT NULL;

CREATE TABLE destination_claims (
    directory_identity BLOB NOT NULL CHECK (length(directory_identity) = 16),
    filename BLOB NOT NULL CHECK (length(filename) > 0),
    download_id INTEGER NOT NULL UNIQUE REFERENCES downloads(id) ON DELETE RESTRICT,
    PRIMARY KEY (directory_identity, filename)
) STRICT, WITHOUT ROWID;

CREATE TABLE publication_intents (
    download_id INTEGER PRIMARY KEY,
    generation INTEGER NOT NULL,
    directory_path BLOB NOT NULL CHECK (length(directory_path) > 0),
    anchor_token TEXT NOT NULL CHECK (length(anchor_token) = 32),
    anchor_identity BLOB NOT NULL CHECK (length(anchor_identity) = 16),
    anchor_birth BLOB NOT NULL CHECK (length(anchor_birth) = 16),
    directory_birth BLOB NOT NULL CHECK (length(directory_birth) = 16),
    cleanup_pending INTEGER NOT NULL DEFAULT 1 CHECK (cleanup_pending IN (0, 1)),
    warning TEXT,
    FOREIGN KEY (download_id, generation) REFERENCES download_attempts(download_id, generation)
) STRICT;

DROP TRIGGER downloads_guard_publication;
CREATE TRIGGER downloads_guard_publication
BEFORE UPDATE OF state ON downloads
WHEN NEW.state IN ('finalizing', 'completed') AND NOT EXISTS (
    SELECT 1 FROM download_attempts a
    JOIN publication_intents p USING (download_id, generation)
    JOIN destination_claims c USING (download_id)
    WHERE a.download_id = NEW.id AND a.generation = NEW.generation
        AND a.transport_complete = 1 AND a.verified_sha256 IS NOT NULL
        AND a.stage_identity <> p.anchor_identity AND c.directory_identity = NEW.destination_identity
        AND c.filename = NEW.destination_filename
        AND (NEW.trusted_length IS NULL OR NEW.trusted_length = a.durable_bytes)
        AND (NEW.trusted_sha256 IS NULL OR NEW.trusted_sha256 = a.verified_sha256)
)
BEGIN
    SELECT RAISE(ABORT, 'publication requires verified evidence and destination claim');
END;
