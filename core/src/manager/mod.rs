mod publication;
mod resume;
mod retry;
mod store;
mod worker;

#[cfg(all(test, target_os = "macos"))]
mod tests;

use crate::{
    DownloadConfig, DownloadError, download, http,
    storage::{
        PublicationIdentity, Stage, StageIdentity, bind_destination, stage_absent, sync_staging,
    },
};
pub use retry::RetryPolicy;
use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use store::{Checkpoint, Headers, Store, Stored};
use thiserror::Error;
use tokio::sync::{oneshot, watch};

type Result<T> = std::result::Result<T, ManagerError>;
type Reply<T> = oneshot::Sender<Result<T>>;

#[derive(Debug, Copy, Clone, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct DownloadId(i64);

impl DownloadId {
    pub fn from_number(number: i64) -> Option<Self> {
        (number > 0).then_some(Self(number))
    }

    pub fn number(self) -> i64 {
        self.0
    }
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum DownloadState {
    Queued,
    Connecting,
    Downloading,
    Pausing,
    Paused,
    Retrying,
    Verifying,
    Finalizing,
    Completed,
    Failed,
    Cancelled,
}

impl DownloadState {
    const ALL: [Self; 11] = [
        Self::Queued,
        Self::Connecting,
        Self::Downloading,
        Self::Pausing,
        Self::Paused,
        Self::Retrying,
        Self::Verifying,
        Self::Finalizing,
        Self::Completed,
        Self::Failed,
        Self::Cancelled,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Connecting => "connecting",
            Self::Downloading => "downloading",
            Self::Pausing => "pausing",
            Self::Paused => "paused",
            Self::Retrying => "retrying",
            Self::Verifying => "verifying",
            Self::Finalizing => "finalizing",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == value)
    }

    fn active(self) -> bool {
        matches!(
            self,
            Self::Connecting | Self::Downloading | Self::Pausing | Self::Verifying
        )
    }
}

/// Optional integrity expectations belonging to one newly queued job.
#[derive(Clone, Copy, Default)]
pub struct DownloadExpectations {
    pub length: Option<u64>,
    pub sha256: Option<[u8; 32]>,
}

#[derive(Clone)]
pub struct ManagerConfig {
    pub transfer: DownloadConfig,
    pub retry: RetryPolicy,
    pub checkpoint_bytes: u64,
    pub checkpoint_interval: Duration,
    /// Conservative aggregate reservation for managed stages, including retained partials.
    pub max_staging_bytes: u64,
}

impl Default for ManagerConfig {
    fn default() -> Self {
        Self {
            transfer: DownloadConfig::default(),
            retry: RetryPolicy::default(),
            checkpoint_bytes: 4 * 1024 * 1024,
            checkpoint_interval: Duration::from_secs(2),
            max_staging_bytes: 16 * 1024 * 1024 * 1024,
        }
    }
}

#[derive(Clone)]
pub struct Snapshot {
    pub id: DownloadId,
    pub state: DownloadState,
    pub generation: i64,
    pub destination: PathBuf,
    pub received_bytes: u64,
    pub written_bytes: u64,
    pub durable_bytes: u64,
    pub initial_durable_bytes: u64,
    pub newly_received_bytes: u64,
    pub retry_count: u32,
    /// Retry deadline in Unix milliseconds, retained while paused. The maximum
    /// integer denotes a delay beyond the representable time range.
    pub retry_at_ms: Option<i64>,
    /// The saved deadline predates storage of the uncapped server delay.
    pub retry_deadline_unknown: bool,
    pub expected_length: Option<u64>,
    /// Average while receiving data in the current attempt.
    pub bytes_per_second: Option<f64>,
    pub eta: Option<Duration>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub error_category: Option<String>,
    /// Outstanding synchronization or cleanup after publication was granted.
    pub publication_warning: Option<String>,
}

impl fmt::Debug for Snapshot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Snapshot")
            .field("id", &self.id)
            .field("state", &self.state)
            .field("generation", &self.generation)
            .field("durable_bytes", &self.durable_bytes)
            .field("error_category", &self.error_category)
            .field("publication_warning", &self.publication_warning)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Error)]
pub enum ManagerError {
    #[error("download manager is closed")]
    Closed,
    #[error("the queue already has an owner")]
    AlreadyOpen,
    #[error("the queue requires a private database directory and files")]
    PrivateStore,
    #[error("unsupported queue schema")]
    SchemaVersion,
    #[error("queue database operation failed")]
    Database,
    #[error("unknown download")]
    UnknownDownload,
    #[error("the command is not valid in state {0:?}")]
    InvalidState(DownloadState),
    #[error("another download holds a claim on this destination")]
    DestinationClaimed,
    #[error("server retry time is outside the automatic retry window")]
    RetryDeferred,
    #[error("the prior engine did not record a reliable server retry time")]
    RetryDeadlineUnknown,
    #[error("publication has started")]
    TooLate,
    #[error("stale download attempt")]
    StaleGeneration,
    #[error("manager limits are invalid or staging capacity is exhausted")]
    Capacity,
    #[error("could not start a worker thread")]
    Worker,
    #[error(transparent)]
    Transfer(#[from] DownloadError),
}

impl From<rusqlite::Error> for ManagerError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Database
    }
}

impl ManagerError {
    fn category(&self) -> &'static str {
        match self {
            Self::Transfer(error) => match error {
                DownloadError::InvalidUrl | DownloadError::Configuration(_) => "configuration",
                DownloadError::Status(_) | DownloadError::Redirect | DownloadError::Framing(_) => {
                    "http"
                }
                DownloadError::ConnectTimeout
                | DownloadError::HeaderTimeout
                | DownloadError::BodyTimeout => "timeout",
                DownloadError::Connect | DownloadError::Transport | DownloadError::Body => {
                    "network"
                }
                DownloadError::Length | DownloadError::Digest | DownloadError::Readback => {
                    "integrity"
                }
                DownloadError::Limit => "capacity",
                DownloadError::DestinationExists => "destination_conflict",
                DownloadError::PublishedPathUnavailable => "publication_uncertain",
                DownloadError::Storage(_) | DownloadError::DestinationUnavailable => "storage",
                DownloadError::Worker => "worker",
            },
            Self::Capacity => "capacity",
            Self::Database | Self::Closed => "database",
            _ => "worker",
        }
    }
}

#[derive(Clone)]
pub struct DownloadManager {
    control: Arc<Control>,
}

struct Control(mpsc::Sender<Message>);

impl Drop for Control {
    fn drop(&mut self) {
        let _ = self.0.send(Message::Shutdown(None));
    }
}

impl DownloadManager {
    /// Open or create a private queue directory. The manager holds its exclusive
    /// lock until shutdown has joined all workers and closed SQLite.
    pub async fn open(directory: impl Into<PathBuf>, config: ManagerConfig) -> Result<Self> {
        Self::open_with(directory.into(), config, worker::Source::Http).await
    }

    async fn open_with(
        directory: PathBuf,
        config: ManagerConfig,
        source: worker::Source,
    ) -> Result<Self> {
        download::validate(&config.transfer)?;
        if config.checkpoint_bytes == 0
            || config.checkpoint_interval.is_zero()
            || config.transfer.max_bytes > i64::MAX as u64
            || config.max_staging_bytes > i64::MAX as u64
            || config.retry.base_delay.is_zero()
            || config.retry.base_delay > config.retry.max_delay
            || config.retry.max_delay > Duration::from_secs(86_400)
        {
            return Err(ManagerError::Capacity);
        }
        let (sender, receiver) = mpsc::channel();
        let control = Arc::new(Control(sender.clone()));
        let (initialized, ready) = oneshot::channel();
        thread::Builder::new()
            .name("download-manager".into())
            .spawn(move || {
                let store = Store::open(&directory).and_then(|mut store| {
                    recover(&mut store, &source)?;
                    Ok(store)
                });
                match store {
                    Ok(store) => {
                        if initialized.send(Ok(())).is_ok() {
                            Coordinator {
                                store,
                                config,
                                sender,
                                active: HashMap::new(),
                                retries: HashMap::new(),
                                retry_delays: HashMap::new(),
                                shutdown: Vec::new(),
                                closing: false,
                                broken: false,
                                source,
                            }
                            .run(receiver);
                        }
                    }
                    Err(error) => {
                        let _ = initialized.send(Err(error));
                    }
                }
            })
            .map_err(|_| ManagerError::Worker)?;
        ready.await.map_err(|_| ManagerError::Closed)??;
        Ok(Self { control })
    }

    fn submit<T>(
        &self,
        command: impl FnOnce(Reply<T>) -> Message,
    ) -> Result<oneshot::Receiver<Result<T>>> {
        let (reply, receiver) = oneshot::channel();
        self.control
            .0
            .send(command(reply))
            .map_err(|_| ManagerError::Closed)?;
        Ok(receiver)
    }

    /// Create a queued job using this manager's configured transfer expectations.
    /// Source URLs are private queue metadata and are omitted from snapshots.
    pub async fn add(
        &self,
        url: impl Into<String>,
        destination: impl Into<PathBuf>,
    ) -> Result<DownloadId> {
        let url = url.into();
        let destination = destination.into();
        self.submit(|reply| Message::Add(url, destination, None, reply))?
            .await
            .map_err(|_| ManagerError::Closed)?
    }

    /// Queue a job with explicit expectations, independent of manager defaults.
    pub async fn add_with_expectations(
        &self,
        url: impl Into<String>,
        destination: impl Into<PathBuf>,
        expectations: DownloadExpectations,
    ) -> Result<DownloadId> {
        let url = url.into();
        let destination = destination.into();
        self.submit(|reply| Message::Add(url, destination, Some(expectations), reply))?
            .await
            .map_err(|_| ManagerError::Closed)?
    }

    /// Start a queued job. Use `resume` for a paused job.
    pub async fn start(&self, id: DownloadId) -> Result<Snapshot> {
        self.submit(|reply| Message::Start(id, reply))?
            .await
            .map_err(|_| ManagerError::Closed)?
    }

    /// Resume a paused download after validating its retained checkpoint.
    /// A saved server delay still applies. A deadline outside the configured
    /// automatic window returns `RetryDeferred` and leaves the job paused.
    pub async fn resume(&self, id: DownloadId) -> Result<Snapshot> {
        self.submit(|reply| Message::Resume(id, reply))?
            .await
            .map_err(|_| ManagerError::Closed)?
    }

    /// Wait for the worker to finish its current write and persist its checkpoint.
    pub async fn pause(&self, id: DownloadId) -> Result<Snapshot> {
        self.submit(|reply| Message::Stop(id, Stop::Pause, reply))?
            .await
            .map_err(|_| ManagerError::Closed)?
    }

    /// Stop an attempt and settle its stage. Once publication is granted,
    /// cancellation returns TooLate.
    pub async fn cancel(&self, id: DownloadId) -> Result<Snapshot> {
        self.submit(|reply| Message::Stop(id, Stop::Cancel, reply))?
            .await
            .map_err(|_| ManagerError::Closed)?
    }

    pub async fn snapshot(&self, id: DownloadId) -> Result<Snapshot> {
        self.submit(|reply| Message::Snapshot(id, reply))?
            .await
            .map_err(|_| ManagerError::Closed)?
    }

    pub async fn list(&self) -> Result<Vec<Snapshot>> {
        self.submit(Message::List)?
            .await
            .map_err(|_| ManagerError::Closed)?
    }

    /// Stop accepting work, pause interruptible transfers and drain publication.
    /// Returns after the database and its ownership lock have closed.
    pub async fn shutdown(&self) -> Result<()> {
        self.submit(|reply| Message::Shutdown(Some(reply)))?
            .await
            .map_err(|_| ManagerError::Closed)?
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    id: DownloadId,
    generation: i64,
}

impl Key {
    fn from(snapshot: &Snapshot) -> Self {
        Self {
            id: snapshot.id,
            generation: snapshot.generation,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    Continue,
    Pause,
    Cancel,
}

enum Event {
    Stage(StageIdentity, [u8; 32]),
    Headers(Headers),
    Checkpoint(Checkpoint, bool),
    Verified([u8; 32], PublicationIdentity),
}

enum Outcome {
    Paused,
    Cancelled,
    Published(Box<publication::Published>),
    PublicationPending,
    Failed(&'static str),
    Retry(&'static str, Option<String>),
    Restart,
}

enum Message {
    Add(
        String,
        PathBuf,
        Option<DownloadExpectations>,
        Reply<DownloadId>,
    ),
    Start(DownloadId, Reply<Snapshot>),
    Resume(DownloadId, Reply<Snapshot>),
    Stop(DownloadId, Stop, Reply<Snapshot>),
    Snapshot(DownloadId, Reply<Snapshot>),
    List(Reply<Vec<Snapshot>>),
    Shutdown(Option<Reply<()>>),
    Worker(Key, Event, mpsc::SyncSender<Result<bool>>),
    Done(Key, Outcome),
}

struct Active {
    generation: i64,
    handle: JoinHandle<()>,
    stop: watch::Sender<Stop>,
    progress: Arc<Mutex<Option<worker::Progress>>>,
    waiters: Vec<Reply<Snapshot>>,
}

struct Coordinator {
    store: Store,
    config: ManagerConfig,
    sender: mpsc::Sender<Message>,
    active: HashMap<DownloadId, Active>,
    retries: HashMap<DownloadId, Instant>,
    retry_delays: HashMap<DownloadId, (Instant, Duration)>,
    shutdown: Vec<Reply<()>>,
    closing: bool,
    broken: bool,
    source: worker::Source,
}

impl Coordinator {
    fn run(mut self, receiver: mpsc::Receiver<Message>) {
        while !self.closing || !self.active.is_empty() {
            let next = if let Some(due) = self.retries.values().min() {
                receiver.recv_timeout(due.saturating_duration_since(Instant::now()))
            } else {
                receiver
                    .recv()
                    .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
            };
            match next {
                Ok(message) => self.dispatch(message),
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if !self.closing {
                self.start_due_retries();
            }
        }
        let Self {
            store,
            shutdown,
            broken,
            ..
        } = self;
        drop(store);
        for reply in shutdown {
            let _ = reply.send(if broken {
                Err(ManagerError::Database)
            } else {
                Ok(())
            });
        }
    }

    fn dispatch(&mut self, message: Message) {
        match message {
            Message::Add(url, destination, expectations, reply) => {
                let result = self.open_for_commands().and_then(|()| {
                    let url = http::parse_url(&url)?;
                    let expectations = expectations.unwrap_or(DownloadExpectations {
                        length: self.config.transfer.trusted_length,
                        sha256: self.config.transfer.trusted_sha256,
                    });
                    if expectations
                        .length
                        .is_some_and(|length| length > self.config.transfer.max_bytes)
                    {
                        return Err(ManagerError::Capacity);
                    }
                    let destination = bind_destination(&destination)?;
                    self.store.add(
                        url.as_str(),
                        destination,
                        expectations.length,
                        expectations.sha256,
                        self.config.retry.max_retries,
                    )
                });
                self.respond(reply, result);
            }
            Message::Start(id, reply) => {
                let result = self.open_for_commands().and_then(|()| self.start(id));
                self.respond(reply, result);
            }
            Message::Resume(id, reply) => {
                let result = self.open_for_commands().and_then(|()| self.resume(id));
                self.respond(reply, result);
            }
            Message::Stop(id, stop, reply) => {
                let result = self.open_for_commands().and_then(|()| self.stop(id, stop));
                if matches!(&result, Ok(None)) {
                    if let Some(active) = self.active.get_mut(&id) {
                        active.waiters.push(reply);
                    } else {
                        self.respond(reply, Err(ManagerError::StaleGeneration));
                    }
                } else {
                    self.respond(
                        reply,
                        result.and_then(|snapshot| snapshot.ok_or(ManagerError::StaleGeneration)),
                    );
                }
            }
            Message::Snapshot(id, reply) => {
                let result = self.snapshot(id);
                self.respond(reply, result);
            }
            Message::List(reply) => {
                let result = self.store.list().map(|rows| {
                    rows.into_iter()
                        .map(|job| self.attach_progress(job.snapshot))
                        .collect()
                });
                self.respond(reply, result);
            }
            Message::Shutdown(reply) => {
                self.shutdown.extend(reply);
                self.begin_shutdown();
            }
            Message::Worker(key, event, reply) => {
                let result = self.on_event(key, event);
                self.observe_database_error(&result);
                let _ = reply.send(result);
            }
            Message::Done(key, outcome) => self.done(key, outcome),
        }
    }

    fn respond<T>(&mut self, reply: Reply<T>, result: Result<T>) {
        self.observe_database_error(&result);
        let _ = reply.send(result);
    }

    fn observe_database_error<T>(&mut self, result: &Result<T>) {
        if matches!(result, Err(ManagerError::Database)) {
            self.broken = true;
            self.begin_shutdown();
        }
    }

    fn open_for_commands(&self) -> Result<()> {
        if self.closing {
            Err(ManagerError::Closed)
        } else {
            Ok(())
        }
    }

    fn start(&mut self, id: DownloadId) -> Result<Snapshot> {
        let job = self.store.get(id)?;
        if job.snapshot.state != DownloadState::Queued || self.active.contains_key(&id) {
            return Err(ManagerError::InvalidState(job.snapshot.state));
        }
        self.launch(job, false)
    }

    fn resume(&mut self, id: DownloadId) -> Result<Snapshot> {
        let job = self.store.get(id)?;
        if job.snapshot.state != DownloadState::Paused || self.active.contains_key(&id) {
            return Err(ManagerError::InvalidState(job.snapshot.state));
        }
        if job.snapshot.retry_deadline_unknown {
            return Err(ManagerError::RetryDeadlineUnknown);
        }
        if job.snapshot.retry_at_ms == Some(i64::MAX) {
            return Err(ManagerError::RetryDeferred);
        }
        let remaining = job.snapshot.retry_at_ms.map_or(Duration::ZERO, |deadline| {
            Duration::from_millis(deadline.saturating_sub(store::now()).max(0) as u64)
        });
        let remaining = self.retry_delays.get(&id).map_or(remaining, |(at, delay)| {
            remaining.max(delay.saturating_sub(at.elapsed()))
        });
        if !remaining.is_zero() {
            if remaining > self.config.retry.max_delay {
                return Err(ManagerError::RetryDeferred);
            }
            self.store.change(
                Key::from(&job.snapshot),
                DownloadState::Paused,
                DownloadState::Retrying,
            )?;
            self.retries.insert(id, Instant::now() + remaining);
            return self.snapshot(id);
        }
        self.launch(job, false)
    }

    fn launch(&mut self, prior: Stored, restart: bool) -> Result<Snapshot> {
        let id = prior.snapshot.id;
        if self.active.contains_key(&id) {
            return Err(ManagerError::StaleGeneration);
        }
        let reserve = prior
            .trusted_length
            .unwrap_or(self.config.transfer.max_bytes);
        if reserve > self.config.transfer.max_bytes
            || (!restart && prior.snapshot.durable_bytes > reserve)
        {
            return Err(ManagerError::Capacity);
        }
        #[cfg(all(test, target_os = "macos"))]
        if restart {
            self.source.reach(tests::Phase::BeforeFresh);
        }
        let generation =
            self.store
                .start(&prior, reserve, self.config.max_staging_bytes, restart)?;
        let key = Key { id, generation };
        if restart {
            #[cfg(all(test, target_os = "macos"))]
            self.source.reach(tests::Phase::FreshCommitted);
            let fresh = self.store.get(id)?;
            reclaim_retired(&mut self.store, &fresh, &self.source)?;
            #[cfg(all(test, target_os = "macos"))]
            self.source.reach(tests::Phase::FreshReclaimed);
            match self
                .store
                .reserve_replacement(key, reserve, self.config.max_staging_bytes)
            {
                Ok(()) => (),
                Err(ManagerError::Capacity) => {
                    self.store.settled(
                        key,
                        DownloadState::Connecting,
                        DownloadState::Failed,
                        Some("capacity"),
                        None,
                        false,
                    )?;
                    return self.snapshot(id);
                }
                Err(error) => return Err(error),
            }
        }
        let job = self.store.get(id)?;
        self.retry_delays.remove(&id);
        let (stop, receiver) = watch::channel(Stop::Continue);
        let progress = Arc::new(Mutex::new(None));
        let worker = worker::Worker {
            config: self.config.clone(),
            job,
            key,
            sender: self.sender.clone(),
            stop: receiver,
            progress: progress.clone(),
            source: self.source.clone(),
        };
        let result_sender = self.sender.clone();
        let handle = thread::Builder::new()
            .name("download-worker".into())
            .spawn(move || {
                let outcome =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| worker.run()))
                        .unwrap_or(Outcome::Failed("worker"));
                let _ = result_sender.send(Message::Done(key, outcome));
            });
        match handle {
            Ok(handle) => self.active.insert(
                id,
                Active {
                    generation,
                    stop,
                    progress,
                    handle,
                    waiters: Vec::new(),
                },
            ),
            Err(_) => {
                self.store.settled(
                    key,
                    DownloadState::Connecting,
                    DownloadState::Failed,
                    Some("worker"),
                    None,
                    false,
                )?;
                return Err(ManagerError::Worker);
            }
        };
        self.snapshot(id)
    }

    fn start_due_retries(&mut self) {
        let now = Instant::now();
        let due: Vec<_> = self
            .retries
            .iter()
            .filter(|(_, deadline)| **deadline <= now)
            .map(|(id, _)| *id)
            .collect();
        for id in due {
            self.retries.remove(&id);
            let result = self.store.get(id).and_then(|job| {
                if job.snapshot.state != DownloadState::Retrying {
                    return Ok(());
                }
                let key = Key::from(&job.snapshot);
                match self.launch(job, false) {
                    Ok(_) | Err(ManagerError::Worker) => Ok(()),
                    Err(ManagerError::Capacity) => self.store.settled(
                        key,
                        DownloadState::Retrying,
                        DownloadState::Failed,
                        Some("capacity"),
                        None,
                        false,
                    ),
                    Err(error) => Err(error),
                }
            });
            self.observe_database_error(&result);
            if self.closing {
                return;
            }
        }
    }

    fn stop(&mut self, id: DownloadId, stop: Stop) -> Result<Option<Snapshot>> {
        let job = self.store.get(id)?;
        let snapshot = &job.snapshot;
        let state = snapshot.state;
        let key = Key::from(snapshot);
        if state == DownloadState::Finalizing || state == DownloadState::Completed {
            return Err(ManagerError::TooLate);
        }
        match (state, stop) {
            (DownloadState::Paused, Stop::Pause) | (DownloadState::Cancelled, Stop::Cancel) => {
                return Ok(Some(job.snapshot));
            }
            (DownloadState::Queued, Stop::Pause) => {
                self.store.change(key, state, DownloadState::Paused)?
            }
            (DownloadState::Queued, Stop::Cancel) => {
                self.store.change(key, state, DownloadState::Cancelled)?
            }
            (DownloadState::Paused, Stop::Cancel) => self.cancel_retained(&job)?,
            (DownloadState::Retrying, Stop::Pause) => {
                self.store.change(key, state, DownloadState::Paused)?;
                self.retries.remove(&id);
            }
            (DownloadState::Retrying, Stop::Cancel) => {
                self.cancel_retained(&job)?;
                self.retries.remove(&id);
            }
            (_, mode) if state.active() => {
                let active = self
                    .active
                    .get(&id)
                    .filter(|active| active.generation == key.generation)
                    .ok_or(ManagerError::StaleGeneration)?;
                if state != DownloadState::Pausing {
                    self.store.change(key, state, DownloadState::Pausing)?;
                }
                if *active.stop.borrow() != Stop::Cancel {
                    active.stop.send_replace(mode);
                }
                return Ok(None);
            }
            _ => return Err(ManagerError::InvalidState(state)),
        }
        if stop == Stop::Cancel {
            self.retry_delays.remove(&id);
        }
        Ok(Some(self.snapshot(id)?))
    }

    fn cancel_retained(&mut self, job: &Stored) -> Result<()> {
        let key = Key::from(&job.snapshot);
        let cleanup = if job.stage.is_some() {
            restore_stage(job).and_then(|stage| stage.discard())
        } else {
            Ok(())
        };
        match cleanup {
            Ok(()) => self.store.settled(
                key,
                job.snapshot.state,
                DownloadState::Cancelled,
                None,
                None,
                true,
            ),
            Err(_) => self.store.settled(
                key,
                job.snapshot.state,
                DownloadState::Failed,
                Some("staging_changed"),
                None,
                false,
            ),
        }
    }

    fn attach_progress(&self, mut snapshot: Snapshot) -> Snapshot {
        if matches!(
            snapshot.state,
            DownloadState::Downloading | DownloadState::Pausing
        ) && let Some(progress) = self
            .active
            .get(&snapshot.id)
            .filter(|active| active.generation == snapshot.generation)
            .and_then(|active| active.progress.lock().ok().and_then(|value| *value))
        {
            snapshot.written_bytes = snapshot.written_bytes.max(progress.written);
            snapshot.received_bytes = snapshot.received_bytes.max(progress.received);
            snapshot.newly_received_bytes = snapshot
                .received_bytes
                .saturating_sub(snapshot.initial_durable_bytes);
            let seconds = progress.since.elapsed().as_secs_f64();
            let newly_written = progress
                .written
                .saturating_sub(snapshot.initial_durable_bytes);
            if seconds > 0.0 && newly_written > 0 && snapshot.state == DownloadState::Downloading {
                let rate = newly_written as f64 / seconds;
                snapshot.bytes_per_second = Some(rate);
                snapshot.eta = snapshot
                    .expected_length
                    .and_then(|total| total.checked_sub(progress.written))
                    .and_then(|left| Duration::try_from_secs_f64(left as f64 / rate).ok());
            }
        }
        snapshot
    }

    fn snapshot(&self, id: DownloadId) -> Result<Snapshot> {
        Ok(self.attach_progress(self.store.get(id)?.snapshot))
    }

    fn on_event(&mut self, key: Key, event: Event) -> Result<bool> {
        if self.broken {
            return Err(ManagerError::Database);
        }
        let active = self
            .active
            .get(&key.id)
            .filter(|active| active.generation == key.generation)
            .ok_or(ManagerError::StaleGeneration)?;
        let stopping = *active.stop.borrow() != Stop::Continue;
        match event {
            Event::Stage(stage, digest) => self.store.stage(key, stage, digest)?,
            Event::Checkpoint(point, false) => self.store.checkpoint(key, point, false)?,
            _ if stopping || self.closing => return Ok(false),
            Event::Headers(headers) => self.store.headers(key, headers)?,
            Event::Checkpoint(point, true) => self.store.checkpoint(key, point, true)?,
            Event::Verified(digest, intent) => self.store.verified(key, digest, &intent)?,
        }
        Ok(true)
    }

    fn done(&mut self, key: Key, outcome: Outcome) {
        if !self
            .active
            .get(&key.id)
            .is_some_and(|active| active.generation == key.generation)
        {
            return;
        }
        let Some(active) = self.active.remove(&key.id) else {
            return;
        };
        let joined = active.handle.join().is_ok();
        let result = if self.broken {
            Err(ManagerError::Database)
        } else {
            self.settle(
                key,
                if joined {
                    outcome
                } else {
                    Outcome::Failed("worker")
                },
                *active.stop.borrow(),
            )
        };
        self.observe_database_error(&result);
        for reply in active.waiters {
            let result = match &result {
                Ok(snapshot) => Ok(snapshot.clone()),
                Err(ManagerError::Database) => Err(ManagerError::Database),
                Err(_) => Err(ManagerError::Worker),
            };
            let _ = reply.send(result);
        }
    }

    fn settle(&mut self, key: Key, outcome: Outcome, requested: Stop) -> Result<Snapshot> {
        let job = self.store.get(key.id)?;
        let from = job.snapshot.state;
        match outcome {
            Outcome::Retry(..) | Outcome::Restart if requested == Stop::Cancel => {
                self.cancel_retained(&job)?
            }
            Outcome::Restart if requested == Stop::Pause => {
                self.store.change(key, from, DownloadState::Paused)?
            }
            Outcome::Retry(reason, hint) => {
                let available =
                    job.snapshot.retry_count < job.retry_limit.min(self.config.retry.max_retries);
                if available || requested == Stop::Pause {
                    let delay = retry::delay(
                        &self.config.retry,
                        job.snapshot.retry_count,
                        hint.as_deref(),
                    );
                    let (delay, deferred) = match delay {
                        retry::Delay::Automatic(delay) => (delay, false),
                        retry::Delay::Deferred(delay) => (delay, true),
                    };
                    let pause = deferred || requested == Stop::Pause;
                    let deadline = store::now().saturating_add(
                        i64::try_from(delay.as_millis())
                            .unwrap_or(i64::MAX)
                            .saturating_add(1),
                    );
                    let now = Instant::now();
                    self.store.retry(&job, deadline, pause, available)?;
                    self.retry_delays.insert(key.id, (now, delay));
                    if !pause {
                        self.retries.insert(key.id, now + delay);
                    }
                } else {
                    self.store.settled(
                        key,
                        from,
                        DownloadState::Failed,
                        Some(reason),
                        None,
                        false,
                    )?;
                }
            }
            Outcome::Restart => {
                if job.restarts > 0 {
                    self.store.settled(
                        key,
                        from,
                        DownloadState::Failed,
                        Some("representation_changed"),
                        None,
                        false,
                    )?;
                } else {
                    match self.launch(job, true) {
                        Ok(snapshot) => return Ok(snapshot),
                        Err(ManagerError::Capacity) => self.store.settled(
                            key,
                            from,
                            DownloadState::Failed,
                            Some("capacity"),
                            None,
                            false,
                        )?,
                        Err(error) => return Err(error),
                    }
                }
            }
            Outcome::Paused if requested == Stop::Cancel => self.cancel_retained(&job)?,
            Outcome::Paused => self.store.change(key, from, DownloadState::Paused)?,
            Outcome::Cancelled => {
                self.store
                    .settled(key, from, DownloadState::Cancelled, None, None, true)?
            }
            Outcome::Published(publication) => {
                publication::complete(
                    &mut self.store,
                    &job,
                    publication.output,
                    Some(&publication.stage_version),
                    &self.source,
                )?;
            }
            Outcome::PublicationPending => {
                self.store
                    .publication_warning(key, "publication_sync_pending")?;
            }
            Outcome::Failed(reason) if from == DownloadState::Finalizing => {
                if reason == "destination_conflict" {
                    self.store.settled(
                        key,
                        from,
                        DownloadState::Failed,
                        Some(reason),
                        None,
                        false,
                    )?;
                } else {
                    publication::uncertain(&mut self.store, key)?;
                }
            }
            Outcome::Failed(_) if from == DownloadState::Pausing && requested == Stop::Cancel => {
                self.cancel_retained(&job)?;
            }
            Outcome::Failed(reason) => {
                self.store
                    .settled(key, from, DownloadState::Failed, Some(reason), None, false)?
            }
        }
        self.snapshot(key.id)
    }

    fn begin_shutdown(&mut self) {
        if self.closing {
            if self.broken {
                self.signal_shutdown();
            }
            return;
        }
        self.closing = true;
        let ids: Vec<_> = self
            .active
            .keys()
            .chain(self.retries.keys())
            .copied()
            .collect();
        for id in ids {
            if self.broken {
                break;
            }
            if matches!(self.stop(id, Stop::Pause), Err(ManagerError::Database)) {
                self.broken = true;
            }
        }
        if self.broken {
            self.signal_shutdown();
        }
    }

    fn signal_shutdown(&self) {
        for active in self.active.values() {
            if *active.stop.borrow() == Stop::Continue {
                active.stop.send_replace(Stop::Pause);
            }
        }
    }
}

fn restore_stage(job: &Stored) -> std::result::Result<Stage, DownloadError> {
    let stage = job.stage.as_ref().ok_or(DownloadError::Readback)?;
    Stage::restore(
        &job.destination,
        stage,
        job.snapshot.durable_bytes,
        job.prefix.ok_or(DownloadError::Readback)?,
    )
}

fn reclaim_retired(store: &mut Store, job: &Stored, _source: &worker::Source) -> Result<()> {
    if let Some((stage, length, digest)) = store.retired(job)? {
        let removed = match stage_absent(&job.destination, &stage) {
            Ok(true) => sync_staging(&job.destination).is_ok(),
            Ok(false) => Stage::restore(&job.destination, &stage, length, digest)
                .and_then(|file| file.discard())
                .is_ok(),
            Err(_) => false,
        };
        if removed {
            #[cfg(all(test, target_os = "macos"))]
            _source.reach(tests::Phase::FreshUnlinked);
            store.release_retired(job)?;
        }
    }
    Ok(())
}

fn recover(store: &mut Store, source: &worker::Source) -> Result<()> {
    for job in store.list()? {
        reclaim_retired(store, &job, source)?;
        let state = job.snapshot.state;
        let key = Key::from(&job.snapshot);
        if state == DownloadState::Finalizing {
            publication::recover(store, &job, source)?;
        } else if state == DownloadState::Completed && job.cleanup_pending {
            publication::recover_cleanup(store, &job, source)?;
        } else if state == DownloadState::Retrying {
            if job.stage.is_none() || restore_stage(&job).is_ok() {
                store.change(key, state, DownloadState::Paused)?;
            } else {
                store.settled(
                    key,
                    state,
                    DownloadState::Failed,
                    Some("staging_changed"),
                    None,
                    false,
                )?;
            }
        } else if state.active() {
            if job.stage.is_none() || restore_stage(&job).is_ok() {
                if state != DownloadState::Pausing {
                    store.change(key, state, DownloadState::Pausing)?;
                }
                store.reset_to_checkpoint(key)?;
            } else {
                store.settled(
                    key,
                    state,
                    DownloadState::Failed,
                    Some("staging_changed"),
                    None,
                    false,
                )?;
            }
        } else if state == DownloadState::Paused
            && job.stage.is_some()
            && restore_stage(&job).is_err()
        {
            store.settled(
                key,
                state,
                DownloadState::Failed,
                Some("staging_changed"),
                None,
                false,
            )?;
        }
    }
    Ok(())
}
