use super::{DownloadId, DownloadState, ManagerError, Snapshot};
use crate::storage::{Destination, PublicationIdentity, StageIdentity, lock_store};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

type Result<T> = std::result::Result<T, ManagerError>;
const SCHEMA_VERSION: i64 = 3;
const MIGRATION: &str = include_str!("../../migrations/0001_download_queue.sql");
const RESUME_MIGRATION: &str = include_str!("../../migrations/0002_resume_retry.sql");
const PUBLICATION_MIGRATION: &str = include_str!("../../migrations/0003_publication.sql");
const SELECT: &str = "SELECT d.id,d.source_url,d.destination_directory,d.destination_identity,
d.destination_filename,d.trusted_length,d.trusted_sha256,d.state,d.generation,d.published_destination,
d.error_category,d.created_at_ms,d.updated_at_ms,a.stage_name,a.stage_identity,a.expected_length,
a.received_bytes,a.written_bytes,a.durable_bytes,a.durable_sha256,a.effective_url,a.etag,
a.request_context,coalesce(a.transport_complete,0),a.base_bytes,d.retry_limit,d.retry_count,d.retry_at_ms,d.restart_count,
p.directory_path,p.anchor_token,p.anchor_identity,p.cleanup_pending,p.warning,a.verified_sha256,d.retired_generation,d.retry_deadline_unknown,p.anchor_birth,p.directory_birth
FROM downloads d LEFT JOIN download_attempts a ON a.download_id=d.id AND a.generation=d.generation
LEFT JOIN publication_intents p ON p.download_id=d.id AND p.generation=d.generation";

pub(super) struct Store {
    connection: Connection,
    _lock: QueueLock,
}

struct QueueLock(File);

impl Drop for QueueLock {
    fn drop(&mut self) {
        // The connection is dropped first. Unlock explicitly because a process
        // spawning concurrently can briefly inherit the open file description.
        let _ = self.0.unlock();
    }
}

pub(super) struct Stored {
    pub snapshot: Snapshot,
    pub source: String,
    pub destination: Destination,
    pub trusted_length: Option<u64>,
    pub trusted_digest: Option<[u8; 32]>,
    pub stage: Option<StageIdentity>,
    pub prefix: Option<[u8; 32]>,
    pub effective_url: Option<String>,
    pub etag: Option<Vec<u8>>,
    pub context: Option<String>,
    pub complete: bool,
    pub retry_limit: u32,
    pub restarts: u32,
    pub intent: Option<PublicationIdentity>,
    pub cleanup_pending: bool,
    pub verified: Option<[u8; 32]>,
    pub retired_generation: Option<i64>,
}

pub(super) struct Headers {
    pub url: String,
    pub expected: Option<u64>,
    pub etag: Option<Vec<u8>>,
    pub last_modified: Option<Vec<u8>>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Checkpoint {
    pub received: u64,
    pub written: u64,
    pub digest: [u8; 32],
}

pub(super) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}

fn number(value: u64) -> Result<i64> {
    i64::try_from(value).map_err(|_| ManagerError::Capacity)
}

fn count(row: &Row<'_>, column: usize) -> rusqlite::Result<Option<u64>> {
    row.get::<_, Option<i64>>(column)?
        .map(|value| u64::try_from(value).map_err(|_| rusqlite::Error::InvalidQuery))
        .transpose()
}

fn decode_os(bytes: Vec<u8>) -> rusqlite::Result<OsString> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(OsString::from_vec(bytes))
    }
    #[cfg(not(unix))]
    {
        String::from_utf8(bytes)
            .map(OsString::from)
            .map_err(|_| rusqlite::Error::InvalidQuery)
    }
}

fn encode_os(os: &OsStr) -> &[u8] {
    os.as_encoded_bytes()
}

fn array<const N: usize>(bytes: Vec<u8>) -> rusqlite::Result<[u8; N]> {
    bytes.try_into().map_err(|_| rusqlite::Error::InvalidQuery)
}

fn decode(row: &Row<'_>) -> rusqlite::Result<Stored> {
    let destination = Destination {
        directory: PathBuf::from(decode_os(row.get(2)?)?),
        identity: array(row.get(3)?)?,
        filename: decode_os(row.get(4)?)?,
    };
    let stage = match (
        row.get::<_, Option<Vec<u8>>>(13)?,
        row.get::<_, Option<Vec<u8>>>(14)?,
    ) {
        (Some(name), Some(file)) => Some(StageIdentity {
            name: String::from_utf8(name).map_err(|_| rusqlite::Error::InvalidQuery)?,
            file: array(file)?,
        }),
        (None, None) => None,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    let output = row
        .get::<_, Option<Vec<u8>>>(9)?
        .map(decode_os)
        .transpose()?
        .map(PathBuf::from);
    let state = DownloadState::parse(row.get::<_, String>(7)?.as_str())
        .ok_or(rusqlite::Error::InvalidQuery)?;
    Ok(Stored {
        snapshot: Snapshot {
            id: DownloadId(row.get(0)?),
            state,
            generation: row.get(8)?,
            destination: output
                .unwrap_or_else(|| destination.directory.join(&destination.filename)),
            error_category: row.get(10)?,
            publication_warning: row.get(33)?,
            created_at_ms: row.get(11)?,
            updated_at_ms: row.get(12)?,
            expected_length: count(row, 15)?.or(count(row, 5)?),
            received_bytes: count(row, 16)?.unwrap_or(0),
            written_bytes: count(row, 17)?.unwrap_or(0),
            durable_bytes: count(row, 18)?.unwrap_or(0),
            initial_durable_bytes: count(row, 24)?.unwrap_or(0),
            newly_received_bytes: count(row, 16)?
                .unwrap_or(0)
                .saturating_sub(count(row, 24)?.unwrap_or(0)),
            retry_count: row.get(26)?,
            retry_at_ms: row.get(27)?,
            retry_deadline_unknown: row.get(36)?,
            bytes_per_second: None,
            eta: None,
        },
        source: row.get(1)?,
        destination,
        trusted_length: count(row, 5)?,
        trusted_digest: row.get::<_, Option<Vec<u8>>>(6)?.map(array).transpose()?,
        stage,
        prefix: row.get::<_, Option<Vec<u8>>>(19)?.map(array).transpose()?,
        effective_url: row.get(20)?,
        etag: row.get(21)?,
        context: row.get(22)?,
        complete: row.get(23)?,
        retry_limit: row.get(25)?,
        restarts: row.get(28)?,
        intent: row
            .get::<_, Option<Vec<u8>>>(29)?
            .map(|directory| {
                Ok::<_, rusqlite::Error>(PublicationIdentity {
                    directory: PathBuf::from(decode_os(directory)?),
                    token: row.get(30)?,
                    file: array(row.get(31)?)?,
                    file_birth: array(row.get(37)?)?,
                    directory_birth: array(row.get(38)?)?,
                })
            })
            .transpose()?,
        cleanup_pending: row.get::<_, Option<bool>>(32)?.unwrap_or(false),
        verified: row.get::<_, Option<Vec<u8>>>(34)?.map(array).transpose()?,
        retired_generation: row.get(35)?,
    })
}

fn changed(rows: usize) -> Result<()> {
    if rows == 1 {
        Ok(())
    } else {
        Err(ManagerError::StaleGeneration)
    }
}

impl Store {
    pub fn open(directory: &Path) -> Result<Self> {
        let (path, lock) = lock_store(directory)?;
        let lock = QueueLock(lock);
        let mut connection = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        connection.busy_timeout(Duration::from_secs(3))?;
        let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if !(0..=SCHEMA_VERSION).contains(&version) {
            return Err(ManagerError::SchemaVersion);
        }
        connection.pragma_update(None, "foreign_keys", true)?;
        let mode: String = connection.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(ManagerError::Database);
        }
        connection.pragma_update(None, "synchronous", "FULL")?;
        #[cfg(target_os = "macos")]
        connection.pragma_update(None, "fullfsync", true)?;
        migrate(&mut connection)?;
        Ok(Self {
            connection,
            _lock: lock,
        })
    }

    pub fn add(
        &self,
        source: &str,
        destination: Destination,
        length: Option<u64>,
        digest: Option<[u8; 32]>,
        retry_limit: u32,
    ) -> Result<DownloadId> {
        let timestamp = now();
        self.connection.execute(
            "INSERT INTO downloads(source_url,destination_directory,destination_identity,destination_filename,trusted_length,
             trusted_sha256,state,created_at_ms,updated_at_ms,retry_limit) VALUES (?1,?2,?3,?4,?5,?6,'queued',?7,?7,?8)",
            params![source, encode_os(destination.directory.as_os_str()), destination.identity,
                encode_os(&destination.filename), length.map(number).transpose()?, digest, timestamp, retry_limit],
        )?;
        Ok(DownloadId(self.connection.last_insert_rowid()))
    }

    pub fn get(&self, id: DownloadId) -> Result<Stored> {
        self.connection
            .query_row(&format!("{SELECT} WHERE d.id=?1"), [id.0], decode)
            .optional()?
            .ok_or(ManagerError::UnknownDownload)
    }

    pub fn list(&self) -> Result<Vec<Stored>> {
        let mut statement = self
            .connection
            .prepare(&format!("{SELECT} ORDER BY d.id"))?;
        Ok(statement
            .query_map([], decode)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn start(&mut self, job: &Stored, reserve: u64, limit: u64, restart: bool) -> Result<i64> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let claimed = transaction.execute(
            "INSERT INTO destination_claims(directory_identity,filename,download_id) VALUES (?1,?2,?3)
            ON CONFLICT(directory_identity,filename) DO UPDATE SET download_id=excluded.download_id
            WHERE download_id=excluded.download_id",
            params![job.destination.identity, encode_os(&job.destination.filename), job.snapshot.id.0],
        )?;
        if claimed != 1 {
            return Err(ManagerError::DestinationClaimed);
        }
        let carry = !restart && job.stage.is_some();
        if carry || job.stage.is_none() {
            transaction.execute("UPDATE download_attempts SET reserved_bytes=0 WHERE download_id=?1 AND generation=?2",
                params![job.snapshot.id.0,job.snapshot.generation])?;
        }
        let allocated = transaction
            .query_row(
                "SELECT coalesce(sum(reserved_bytes),0) FROM download_attempts",
                [],
                |row| count(row, 0),
            )?
            .unwrap_or(0);
        if !restart
            && allocated
                .checked_add(reserve)
                .is_none_or(|total| total > limit)
        {
            return Err(ManagerError::Capacity);
        }
        let id = job.snapshot.id.0;
        let generation = job
            .snapshot
            .generation
            .checked_add(1)
            .ok_or(ManagerError::Capacity)?;
        changed(transaction.execute("UPDATE downloads SET state='connecting',generation=?1,updated_at_ms=max(?2,updated_at_ms),
            retry_at_ms=NULL,restart_count=restart_count+?6,
            retired_generation=CASE WHEN ?7 THEN generation ELSE retired_generation END
            WHERE id=?3 AND generation=?4 AND state=?5",
            params![generation, now(), id, job.snapshot.generation,job.snapshot.state.as_str(),restart,restart && job.stage.is_some()])?)?;
        if carry {
            changed(transaction.execute("INSERT INTO download_attempts(download_id,generation,reserved_bytes,stage_name,stage_identity,
                effective_url,expected_length,etag,last_modified,request_context,base_bytes,received_bytes,written_bytes,
                durable_bytes,durable_sha256,transport_complete)
                SELECT download_id,?1,?2,stage_name,stage_identity,effective_url,expected_length,etag,last_modified,request_context,
                durable_bytes,durable_bytes,durable_bytes,durable_bytes,durable_sha256,transport_complete
                FROM download_attempts WHERE download_id=?3 AND generation=?4",
                params![generation,number(reserve)?,id,job.snapshot.generation])?)?;
        } else {
            transaction.execute("INSERT INTO download_attempts(download_id,generation,reserved_bytes) VALUES (?1,?2,?3)", params![id,generation,number(if restart { 0 } else { reserve })?])?;
        }
        transaction.commit()?;
        Ok(generation)
    }

    pub fn retired(&self, job: &Stored) -> Result<Option<(StageIdentity, u64, [u8; 32])>> {
        let Some(generation) = job.retired_generation else {
            return Ok(None);
        };
        Ok(self.connection.query_row(
            "SELECT stage_name,stage_identity,durable_bytes,durable_sha256 FROM download_attempts
             WHERE download_id=?1 AND generation=?2",
            params![job.snapshot.id.0, generation],
            |row| Ok((
                StageIdentity {
                    name: String::from_utf8(row.get(0)?).map_err(|_| rusqlite::Error::InvalidQuery)?,
                    file: array(row.get(1)?)?,
                },
                count(row, 2)?.ok_or(rusqlite::Error::InvalidQuery)?,
                array(row.get(3)?)?,
            )),
        ).optional()?)
    }

    pub fn release_retired(&mut self, job: &Stored) -> Result<()> {
        let generation = job
            .retired_generation
            .ok_or(ManagerError::StaleGeneration)?;
        let transaction = self.connection.transaction()?;
        changed(transaction.execute(
            "UPDATE download_attempts SET reserved_bytes=0 WHERE download_id=?1 AND generation=?2",
            params![job.snapshot.id.0, generation],
        )?)?;
        changed(transaction.execute(
            "UPDATE downloads SET retired_generation=NULL WHERE id=?1 AND retired_generation=?2",
            params![job.snapshot.id.0, generation],
        )?)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn reserve_replacement(&self, key: super::Key, reserve: u64, limit: u64) -> Result<()> {
        let rows = self.connection.execute(
            "UPDATE download_attempts SET reserved_bytes=?1
            WHERE download_id=?2 AND generation=?3 AND reserved_bytes=0
            AND (SELECT coalesce(sum(reserved_bytes),0) FROM download_attempts) <= ?4",
            params![
                number(reserve)?,
                key.id.0,
                key.generation,
                number(limit.checked_sub(reserve).ok_or(ManagerError::Capacity)?)?
            ],
        )?;
        if rows == 1 {
            Ok(())
        } else {
            Err(ManagerError::Capacity)
        }
    }

    pub fn retry(&mut self, job: &Stored, deadline: i64, pause: bool, consume: bool) -> Result<()> {
        let transaction = self.connection.transaction()?;
        let key = super::Key::from(&job.snapshot);
        let mut from = job.snapshot.state;
        if pause && from != DownloadState::Pausing {
            transition(&transaction, key, from, DownloadState::Pausing, None, None)?;
            from = DownloadState::Pausing;
        }
        changed(transaction.execute(
            "UPDATE downloads SET state=?6,retry_count=retry_count+?7,
            retry_at_ms=?1,updated_at_ms=max(?2,updated_at_ms)
            WHERE id=?3 AND generation=?4 AND state=?5 AND (?7=0 OR retry_count<retry_limit)",
            params![
                deadline,
                now(),
                job.snapshot.id.0,
                job.snapshot.generation,
                from.as_str(),
                if pause { "paused" } else { "retrying" },
                consume
            ],
        )?)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn stage(&self, key: super::Key, stage: StageIdentity, digest: [u8; 32]) -> Result<()> {
        changed(self.connection.execute(
            "UPDATE download_attempts SET stage_name=?1,stage_identity=?2,durable_sha256=?3
            WHERE download_id=?4 AND generation=?5 AND stage_name IS NULL",
            params![
                stage.name.as_bytes(),
                stage.file,
                digest,
                key.id.0,
                key.generation
            ],
        )?)
    }

    pub fn headers(&mut self, key: super::Key, headers: Headers) -> Result<()> {
        let transaction = self.connection.transaction()?;
        changed(transaction.execute("UPDATE download_attempts SET effective_url=?1,expected_length=?2,etag=?3,last_modified=?4,request_context=?7
            WHERE download_id=?5 AND generation=?6", params![headers.url, headers.expected.map(number).transpose()?, headers.etag,headers.last_modified,key.id.0,key.generation,super::resume::CONTEXT])?)?;
        let state: String = transaction.query_row(
            "SELECT state FROM downloads WHERE id=?1 AND generation=?2",
            params![key.id.0, key.generation],
            |row| row.get(0),
        )?;
        if state == "connecting" {
            transition(
                &transaction,
                key,
                DownloadState::Connecting,
                DownloadState::Downloading,
                None,
                None,
            )?;
        } else if state != "downloading" {
            return Err(ManagerError::StaleGeneration);
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn checkpoint(&mut self, key: super::Key, point: Checkpoint, complete: bool) -> Result<()> {
        let transaction = self.connection.transaction()?;
        let received = number(point.received)?;
        let written = number(point.written)?;
        changed(transaction.execute("UPDATE download_attempts SET received_bytes=?1,written_bytes=?2,
           durable_bytes=?2,durable_sha256=?3,transport_complete=max(transport_complete,?4) WHERE download_id=?5 AND generation=?6",
           params![received,written,point.digest,complete,key.id.0,key.generation])?)?;
        transaction.execute(
            "UPDATE downloads SET updated_at_ms=max(?1,updated_at_ms) WHERE id=?2",
            params![now(), key.id.0],
        )?;
        if complete {
            transition(
                &transaction,
                key,
                DownloadState::Downloading,
                DownloadState::Verifying,
                None,
                None,
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn verified(
        &mut self,
        key: super::Key,
        verified: [u8; 32],
        intent: &PublicationIdentity,
    ) -> Result<()> {
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO publication_intents(download_id,generation,directory_path,anchor_token,anchor_identity,anchor_birth,directory_birth)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![key.id.0, key.generation, encode_os(intent.directory.as_os_str()), intent.token, intent.file, intent.file_birth, intent.directory_birth],
        )?;
        changed(transaction.execute("UPDATE download_attempts SET verified_sha256=?1 WHERE download_id=?2 AND generation=?3",
            params![verified,key.id.0,key.generation])?)?;
        transition(
            &transaction,
            key,
            DownloadState::Verifying,
            DownloadState::Finalizing,
            None,
            None,
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn complete(&mut self, key: super::Key, path: &Path) -> Result<()> {
        let transaction = self.connection.transaction()?;
        let directory = path.parent().ok_or(ManagerError::Database)?;
        changed(transaction.execute(
            "UPDATE publication_intents SET directory_path=?1, warning=NULL WHERE download_id=?2 AND generation=?3",
            params![encode_os(directory.as_os_str()), key.id.0, key.generation],
        )?)?;
        transition(
            &transaction,
            key,
            DownloadState::Finalizing,
            DownloadState::Completed,
            None,
            Some(path),
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn publication_warning(&self, key: super::Key, warning: &str) -> Result<()> {
        changed(self.connection.execute(
            "UPDATE publication_intents SET warning=?1 WHERE download_id=?2 AND generation=?3",
            params![warning, key.id.0, key.generation],
        )?)
    }

    pub fn publication_cleaned(&mut self, key: super::Key) -> Result<()> {
        let transaction = self.connection.transaction()?;
        changed(transaction.execute(
            "UPDATE publication_intents SET cleanup_pending=0, warning=NULL
             WHERE download_id=?1 AND generation=?2
                AND EXISTS (SELECT 1 FROM downloads WHERE id=?1 AND generation=?2 AND state='completed')",
            params![key.id.0, key.generation],
        )?)?;
        transaction.execute(
            "UPDATE download_attempts SET reserved_bytes=0 WHERE download_id=?1 AND generation=?2",
            params![key.id.0, key.generation],
        )?;
        transaction.execute(
            "DELETE FROM destination_claims WHERE download_id=?1",
            [key.id.0],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn change(&self, key: super::Key, from: DownloadState, to: DownloadState) -> Result<()> {
        if to == DownloadState::Cancelled {
            let transaction = self.connection.unchecked_transaction()?;
            transition(&transaction, key, from, to, None, None)?;
            transaction.execute(
                "DELETE FROM destination_claims WHERE download_id=?1",
                [key.id.0],
            )?;
            transaction.commit()?;
            return Ok(());
        }
        transition(&self.connection, key, from, to, None, None)
    }

    pub fn settled(
        &mut self,
        key: super::Key,
        from: DownloadState,
        to: DownloadState,
        error: Option<&'static str>,
        path: Option<&Path>,
        release: bool,
    ) -> Result<()> {
        let transaction = self.connection.transaction()?;
        transition(&transaction, key, from, to, error, path)?;
        if from == DownloadState::Finalizing && to == DownloadState::Failed {
            transaction.execute(
                "UPDATE publication_intents SET warning=NULL WHERE download_id=?1 AND generation=?2",
                params![key.id.0, key.generation],
            )?;
        }
        if to == DownloadState::Cancelled
            || (to == DownloadState::Failed && error != Some("publication_uncertain"))
        {
            transaction.execute(
                "DELETE FROM destination_claims WHERE download_id=?1",
                [key.id.0],
            )?;
        }
        if release || to == DownloadState::Failed {
            transaction.execute("UPDATE download_attempts SET reserved_bytes=0 WHERE download_id=?1 AND generation=?2
                 AND (?3 OR stage_name IS NULL)", params![key.id.0,key.generation,release])?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn reset_to_checkpoint(&mut self, key: super::Key) -> Result<()> {
        let transaction = self.connection.transaction()?;
        changed(transaction.execute(
            "UPDATE download_attempts SET received_bytes=durable_bytes,written_bytes=durable_bytes
            WHERE download_id=?1 AND generation=?2",
            params![key.id.0, key.generation],
        )?)?;
        transition(
            &transaction,
            key,
            DownloadState::Pausing,
            DownloadState::Paused,
            None,
            None,
        )?;
        transaction.commit()?;
        Ok(())
    }
}

fn transition(
    connection: &Connection,
    key: super::Key,
    from: DownloadState,
    to: DownloadState,
    error: Option<&str>,
    output: Option<&Path>,
) -> Result<()> {
    changed(connection.execute("UPDATE downloads SET state=?1,error_category=?2,published_destination=?3,updated_at_ms=max(?4,updated_at_ms),
        retry_at_ms=CASE WHEN ?1 IN ('failed','cancelled','completed') THEN NULL ELSE retry_at_ms END,
        retry_deadline_unknown=CASE WHEN ?1 IN ('failed','cancelled','completed') THEN 0 ELSE retry_deadline_unknown END
        WHERE id=?5 AND generation=?6 AND state=?7",
        params![to.as_str(),error,output.map(|path| encode_os(path.as_os_str())),now(),key.id.0,key.generation,from.as_str()])?)
}

fn migrate(connection: &mut Connection) -> Result<()> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if !(0..=SCHEMA_VERSION).contains(&version) {
        return Err(ManagerError::SchemaVersion);
    }
    if version == 0 {
        transaction.execute_batch(MIGRATION)?;
    }
    if matches!(version, 0 | 1) {
        transaction.execute_batch(RESUME_MIGRATION)?;
    }
    if version < 3 {
        transaction.execute_batch(PUBLICATION_MIGRATION)?;
        transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }
    transaction.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_a_v1_paused_prefix_without_inventing_request_context() {
        let mut connection = Connection::open_in_memory().unwrap();
        connection
            .pragma_update(None, "foreign_keys", true)
            .unwrap();
        connection.execute_batch(MIGRATION).unwrap();
        connection.execute_batch("
            INSERT INTO downloads(source_url,destination_directory,destination_identity,destination_filename,state,created_at_ms,updated_at_ms)
                VALUES('https://example.invalid/',X'2f746d70',zeroblob(16),X'6f7574','queued',1,1);
            UPDATE downloads SET state='connecting',generation=1 WHERE id=1;
            INSERT INTO download_attempts(download_id,generation,stage_name,stage_identity,durable_sha256,
                expected_length,received_bytes,written_bytes,durable_bytes,reserved_bytes,etag,effective_url)
                VALUES(1,1,X'70617274',zeroblob(16),zeroblob(32),8,4,4,4,8,X'22763122','https://example.invalid/');
            UPDATE downloads SET state='pausing' WHERE id=1;
            UPDATE downloads SET state='paused' WHERE id=1;
            PRAGMA user_version=1;
        ").unwrap();
        migrate(&mut connection).unwrap();
        let row = connection
            .query_row(&format!("{SELECT} WHERE d.id=1"), [], decode)
            .unwrap();
        assert_eq!(row.snapshot.state, DownloadState::Paused);
        assert_eq!(row.snapshot.durable_bytes, 4);
        assert_eq!(row.etag.as_deref(), Some(&b"\"v1\""[..]));
        assert!(row.context.is_none());
        assert_eq!(row.retry_limit, 3);
        assert_eq!(
            connection
                .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap(),
            0
        );
    }

    #[test]
    fn v2_migration_preserves_history_and_refuses_to_invent_publication_or_retry_evidence() {
        let mut connection = Connection::open_in_memory().unwrap();
        connection
            .pragma_update(None, "foreign_keys", true)
            .unwrap();
        connection.execute_batch(MIGRATION).unwrap();
        connection.execute_batch(RESUME_MIGRATION).unwrap();
        connection.execute_batch("
            INSERT INTO downloads(source_url,destination_directory,destination_identity,destination_filename,state,created_at_ms,updated_at_ms)
                VALUES('https://example.invalid/',X'2f746d70',zeroblob(16),X'31','queued',1,1),
                      ('https://example.invalid/',X'2f746d70',zeroblob(16),X'32','queued',1,1),
                      ('https://example.invalid/',X'2f746d70',zeroblob(16),X'33','queued',1,1);
            UPDATE downloads SET state='connecting',generation=1;
            INSERT INTO download_attempts(download_id,generation,stage_name,stage_identity,durable_sha256)
                VALUES(1,1,X'70617274',zeroblob(16),zeroblob(32)),
                      (2,1,X'70617274',zeroblob(16),zeroblob(32)),(3,1,X'70617274',zeroblob(16),zeroblob(32));
            UPDATE downloads SET state='downloading' WHERE id IN (1,2);
            UPDATE download_attempts SET transport_complete=1,verified_sha256=zeroblob(32) WHERE download_id IN (1,2);
            UPDATE downloads SET state='verifying' WHERE id IN (1,2);
            UPDATE downloads SET state='finalizing' WHERE id IN (1,2);
            UPDATE downloads SET state='completed',published_destination=X'2f746d702f32' WHERE id=2;
            UPDATE downloads SET state='retrying',retry_count=1,retry_at_ms=100 WHERE id=3;
            PRAGMA user_version=2;
        ").unwrap();
        migrate(&mut connection).unwrap();
        let lookup = |id| {
            connection
                .query_row(&format!("{SELECT} WHERE d.id=?1"), [id], decode)
                .unwrap()
        };
        let legacy_intent = lookup(1);
        assert_eq!(legacy_intent.snapshot.state, DownloadState::Finalizing);
        assert!(legacy_intent.verified.is_some());
        assert!(legacy_intent.intent.is_none());
        let legacy_complete = lookup(2);
        assert_eq!(legacy_complete.snapshot.state, DownloadState::Completed);
        assert_eq!(legacy_complete.snapshot.destination, Path::new("/tmp/2"));
        assert!(!legacy_complete.cleanup_pending);
        let retry = lookup(3);
        assert_eq!(retry.snapshot.retry_at_ms, Some(100));
        assert!(retry.snapshot.retry_deadline_unknown);
        assert_eq!(retry.snapshot.retry_count, 1);
        assert!(
            transition(
                &connection,
                super::super::Key {
                    id: DownloadId(1),
                    generation: 1
                },
                DownloadState::Finalizing,
                DownloadState::Completed,
                None,
                Some(Path::new("/tmp/1"))
            )
            .is_err()
        );
        assert_eq!(
            connection
                .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap(),
            0
        );
    }

    #[test]
    fn bundled_sqlite_migrates_empty_and_rejects_future_schema() {
        let mut connection = Connection::open_in_memory().unwrap();
        assert_eq!(rusqlite::version(), "3.54.1");
        migrate(&mut connection).unwrap();
        migrate(&mut connection).unwrap();
        let version: i64 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        connection
            .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        assert!(matches!(
            migrate(&mut connection),
            Err(ManagerError::SchemaVersion)
        ));
    }
}
