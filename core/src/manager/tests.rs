mod publication_tests;

use super::*;
use crate::storage::{Stage, bind_destination};
use hyper_util::rt::TokioIo;
use reqwest::{ResponseBuilderExt, Url, header::HeaderValue};
use std::collections::VecDeque;
use std::fs;
use std::io::Write;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::test_support::{Workspace, payload, response, runtime};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Wrote,
    Checkpointed,
    BeforeGrant,
    Prepared,
    AfterGrant,
    AfterPublish,
    PublicationSync,
    BeforeCompleted,
    AfterCompleted,
    CleanupRemovedAnchor,
    RecoveryPublished,
    RecoveryCleanedStage,
    BeforeFresh,
    FreshCommitted,
    FreshUnlinked,
    FreshReclaimed,
}

#[derive(Clone)]
pub(super) struct Fixture {
    raw: Arc<Vec<u8>>,
    stall: bool,
    gate: Option<Arc<Gate>>,
    failure: Option<Phase>,
}

struct Gate {
    phase: Phase,
    arrival: Mutex<Option<oneshot::Sender<()>>>,
    release: Mutex<mpsc::Receiver<()>>,
}

#[derive(Clone)]
pub(super) struct Script {
    remaining: Arc<Mutex<VecDeque<Step>>>,
    active: Arc<Mutex<Option<Fixture>>>,
    seen: Arc<Mutex<Vec<Option<u64>>>>,
}

struct Step {
    fixture: Fixture,
    offset: Option<u64>,
    effective: Option<&'static str>,
}

impl Script {
    fn new(steps: Vec<Step>) -> Self {
        Self {
            remaining: Arc::new(Mutex::new(steps.into())),
            active: Arc::new(Mutex::new(None)),
            seen: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub(super) async fn response(
        &self,
        url: Url,
        range: Option<(u64, HeaderValue)>,
    ) -> std::result::Result<reqwest::Response, http::NetworkFailure> {
        let offset = range.as_ref().map(|(offset, _)| *offset);
        self.seen.lock().unwrap().push(offset);
        let step = self
            .remaining
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected request");
        assert_eq!(offset, step.offset);
        if let Some((_, tag)) = range {
            assert_eq!(tag, "\"v1\"");
        }
        *self.active.lock().unwrap() = Some(step.fixture.clone());
        step.fixture
            .wire_response(Some(
                step.effective
                    .map(|url| Url::parse(url).unwrap())
                    .unwrap_or(url),
            ))
            .await
            .map_err(http::NetworkFailure::from)
    }

    pub(super) fn reach(&self, phase: Phase) {
        let active = self.active.lock().unwrap().clone();
        if let Some(active) = active {
            active.reach(phase);
        }
    }
}

fn step(offset: Option<u64>, status: &str, headers: &str, data: &[u8]) -> Step {
    Step {
        offset,
        effective: None,
        fixture: Fixture {
            raw: Arc::new(response(status, headers, data)),
            stall: false,
            gate: None,
            failure: None,
        },
    }
}

impl Fixture {
    fn new(stall: bool) -> Self {
        let bytes = if stall { b"some".to_vec() } else { payload() };
        let length = if stall { 9 } else { bytes.len() };
        Self {
            raw: Arc::new(response(
                "200 OK",
                &format!("Content-Length: {length}\r\nETag: \"v1\"\r\n"),
                &bytes,
            )),
            stall,
            gate: None,
            failure: None,
        }
    }

    fn gated(stall: bool, phase: Phase) -> (Self, oneshot::Receiver<()>, mpsc::Sender<()>) {
        let (signal, reached) = oneshot::channel();
        let (release, wait) = mpsc::channel();
        let mut fixture = Self::new(stall);
        fixture.gate = Some(Arc::new(Gate {
            phase,
            arrival: Mutex::new(Some(signal)),
            release: Mutex::new(wait),
        }));
        (fixture, reached, release)
    }

    pub(super) fn reach(&self, phase: Phase) {
        if let Some(gate) = &self.gate
            && gate.phase == phase
        {
            let signal = gate.arrival.lock().unwrap().take();
            if let Some(signal) = signal {
                signal.send(()).unwrap();
                gate.release
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap();
            }
        }
    }

    pub(super) fn fails(&self, phase: Phase) -> bool {
        self.failure == Some(phase)
    }

    pub(super) async fn response(&self) -> std::result::Result<reqwest::Response, DownloadError> {
        self.wire_response(None).await
    }

    async fn wire_response(
        &self,
        url: Option<Url>,
    ) -> std::result::Result<reqwest::Response, DownloadError> {
        let (client, mut server) = tokio::io::duplex(4096);
        let raw = self.raw.clone();
        let stall = self.stall;
        tokio::spawn(async move {
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                match server.read_u8().await {
                    Ok(byte) => request.push(byte),
                    Err(_) => return,
                }
            }
            if server.write_all(&raw).await.is_ok() && stall {
                std::future::pending::<()>().await;
            }
        });
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(client))
            .await
            .map_err(|_| DownloadError::Transport)?;
        tokio::spawn(connection);
        let request = hyper::Request::builder()
            .uri("/")
            .body(reqwest::Body::from(""))
            .unwrap();
        let raw = sender
            .send_request(request)
            .await
            .map_err(|_| DownloadError::Transport)?
            .map(reqwest::Body::wrap);
        if let Some(url) = url {
            let (parts, body) = raw.into_parts();
            let mut builder = hyper::Response::builder()
                .url(url)
                .status(parts.status)
                .version(parts.version);
            *builder.headers_mut().unwrap() = parts.headers;
            Ok(builder.body(body).unwrap().into())
        } else {
            Ok(raw.into())
        }
    }
}

fn destination(workspace: &Workspace) -> PathBuf {
    workspace.output().with_file_name("download.bin")
}

fn partial(workspace: &Workspace) -> PathBuf {
    let root = workspace
        .output()
        .with_file_name(".download-manager-staging");
    let mut entries = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "part")
        });
    let partial = entries.next().unwrap();
    assert!(entries.next().is_none());
    partial
}

async fn open(workspace: &Workspace, fixture: Fixture) -> DownloadManager {
    DownloadManager::open_with(
        workspace.output(),
        ManagerConfig {
            checkpoint_bytes: 1,
            ..Default::default()
        },
        worker::Source::Fixture(fixture),
    )
    .await
    .unwrap()
}

async fn add(manager: &DownloadManager, workspace: &Workspace) -> DownloadId {
    manager
        .add(
            "http://example.invalid/fixture?signature=private",
            destination(workspace),
        )
        .await
        .unwrap()
}

async fn reached(signal: oneshot::Receiver<()>) {
    tokio::time::timeout(Duration::from_secs(5), signal)
        .await
        .unwrap()
        .unwrap();
}

async fn state(manager: &DownloadManager, id: DownloadId, expected: DownloadState) -> Snapshot {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snapshot = manager.snapshot(id).await.unwrap();
            if snapshot.state == expected {
                return snapshot;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap()
}

#[test]
fn queue_identity_and_metadata_survive_reopen_and_exclude_second_owner() {
    let workspace = Workspace::new();
    runtime().block_on(async {
        let manager = open(&workspace, Fixture::new(true)).await;
        assert!(matches!(
            DownloadManager::open(workspace.output(), Default::default()).await,
            Err(ManagerError::AlreadyOpen)
        ));
        let id = add(&manager, &workspace).await;
        assert_eq!(id, DownloadId::from_number(id.number()).unwrap());
        let queued = manager.snapshot(id).await.unwrap();
        assert_eq!(queued.state, DownloadState::Queued);
        assert!(queued.eta.is_none());
        manager.shutdown().await.unwrap();
        let reopened = open(&workspace, Fixture::new(true)).await;
        let list = reopened.list().await.unwrap();
        assert_eq!(list[0].id, id);
        assert_eq!(list[0].created_at_ms, queued.created_at_ms);
        assert!(!format!("{list:?}").contains("private"));
        let following = reopened
            .add(
                "https://example.invalid/second",
                destination(&workspace).with_extension("second"),
            )
            .await
            .unwrap();
        assert!(following > id);
        reopened.shutdown().await.unwrap();
    });
}

#[test]
fn pause_joins_writer_and_commits_prefix_and_rejects_duplicate_start_or_stale_events() {
    let workspace = Workspace::new();
    runtime().block_on(async {
        let (fixture, signal, release) = Fixture::gated(true, Phase::Wrote);
        let manager = open(&workspace, fixture).await;
        let id = add(&manager, &workspace).await;
        let first = manager.submit(|reply| Message::Start(id, reply)).unwrap();
        let second = manager.submit(|reply| Message::Start(id, reply)).unwrap();
        assert_eq!(first.await.unwrap().unwrap().generation, 1);
        assert!(matches!(
            second.await.unwrap(),
            Err(ManagerError::InvalidState(_))
        ));
        reached(signal).await;
        let (ack, answer) = mpsc::sync_channel(1);
        manager
            .control
            .0
            .send(Message::Worker(
                Key { id, generation: 9 },
                Event::Verified(
                    [0; 32],
                    PublicationIdentity {
                        directory: workspace.output(),
                        token: "0".repeat(32),
                        file: [1; 16],
                        file_birth: [0; 16],
                        directory_birth: [0; 16],
                    },
                ),
                ack,
            ))
            .unwrap();
        assert!(matches!(
            answer.recv_timeout(Duration::from_secs(5)).unwrap(),
            Err(ManagerError::StaleGeneration)
        ));
        let pending = manager
            .submit(|reply| Message::Stop(id, Stop::Pause, reply))
            .unwrap();
        assert_eq!(
            manager.snapshot(id).await.unwrap().state,
            DownloadState::Pausing
        );
        release.send(()).unwrap();
        let paused = pending.await.unwrap().unwrap();
        assert_eq!(paused.state, DownloadState::Paused);
        assert_eq!(
            (
                paused.received_bytes,
                paused.written_bytes,
                paused.durable_bytes
            ),
            (4, 4, 4)
        );
        assert_eq!(fs::read(partial(&workspace)).unwrap(), b"some");
        assert!(!destination(&workspace).exists());
        assert_eq!(
            manager.pause(id).await.unwrap().state,
            DownloadState::Paused
        );
        assert!(matches!(
            manager.start(id).await,
            Err(ManagerError::InvalidState(DownloadState::Paused))
        ));
        let cancelled = manager.cancel(id).await.unwrap();
        assert_eq!(cancelled.state, DownloadState::Cancelled);
        assert_eq!(
            manager.cancel(id).await.unwrap().state,
            DownloadState::Cancelled
        );
        assert_eq!(
            fs::read_dir(
                workspace
                    .output()
                    .with_file_name(".download-manager-staging")
            )
            .unwrap()
            .count(),
            0
        );
        manager.shutdown().await.unwrap();
    });
}

#[test]
fn cancelling_active_work_removes_only_owned_stage() {
    let workspace = Workspace::new();
    runtime().block_on(async {
        let (fixture, signal, release) = Fixture::gated(true, Phase::Wrote);
        let manager = open(&workspace, fixture).await;
        let id = add(&manager, &workspace).await;
        manager.start(id).await.unwrap();
        reached(signal).await;
        let path = partial(&workspace);
        let other = path.with_file_name("unrelated");
        fs::write(&other, b"keep").unwrap();
        let pending = manager
            .submit(|reply| Message::Stop(id, Stop::Cancel, reply))
            .unwrap();
        assert_eq!(
            manager.snapshot(id).await.unwrap().state,
            DownloadState::Pausing
        );
        release.send(()).unwrap();
        assert_eq!(
            pending.await.unwrap().unwrap().state,
            DownloadState::Cancelled
        );
        assert!(!path.exists());
        assert!(!destination(&workspace).exists());
        assert_eq!(fs::read(other).unwrap(), b"keep");
        manager.shutdown().await.unwrap();
    });
}

#[test]
fn publication_grant_serializes_cancellation() {
    for phase in [Phase::BeforeGrant, Phase::AfterGrant] {
        let workspace = Workspace::new();
        runtime().block_on(async {
            let (fixture, signal, release) = Fixture::gated(false, phase);
            let manager = open(&workspace, fixture).await;
            let id = add(&manager, &workspace).await;
            manager.start(id).await.unwrap();
            reached(signal).await;
            if phase == Phase::BeforeGrant {
                assert_eq!(
                    manager.snapshot(id).await.unwrap().state,
                    DownloadState::Verifying
                );
                let pending = manager
                    .submit(|reply| Message::Stop(id, Stop::Cancel, reply))
                    .unwrap();
                assert_eq!(
                    manager.snapshot(id).await.unwrap().state,
                    DownloadState::Pausing
                );
                release.send(()).unwrap();
                assert_eq!(
                    pending.await.unwrap().unwrap().state,
                    DownloadState::Cancelled
                );
                assert!(!destination(&workspace).exists());
            } else {
                assert_eq!(
                    manager.snapshot(id).await.unwrap().state,
                    DownloadState::Finalizing
                );
                assert!(matches!(
                    manager.cancel(id).await,
                    Err(ManagerError::TooLate)
                ));
                release.send(()).unwrap();
                let completed = state(&manager, id, DownloadState::Completed).await;
                assert_eq!(fs::read(completed.destination).unwrap(), payload());
                assert_eq!(completed.durable_bytes, completed.written_bytes);
            }
            manager.shutdown().await.unwrap();
        });
    }
}

#[test]
fn shutdown_checkpoints_while_waiting_for_network_and_releases_ownership() {
    let workspace = Workspace::new();
    runtime().block_on(async {
        let (fixture, signal, release) = Fixture::gated(true, Phase::Checkpointed);
        let manager = open(&workspace, fixture).await;
        let id = add(&manager, &workspace).await;
        manager.start(id).await.unwrap();
        reached(signal).await;
        assert_eq!(manager.snapshot(id).await.unwrap().durable_bytes, 4);
        assert_eq!(fs::read(partial(&workspace)).unwrap(), b"some");
        let drained = manager
            .submit(|reply| Message::Shutdown(Some(reply)))
            .unwrap();
        assert_eq!(
            manager.snapshot(id).await.unwrap().state,
            DownloadState::Pausing
        );
        release.send(()).unwrap();
        drained.await.unwrap().unwrap();
        let reopened = open(&workspace, Fixture::new(true)).await;
        let paused = reopened.snapshot(id).await.unwrap();
        assert_eq!(paused.state, DownloadState::Paused);
        assert_eq!(paused.durable_bytes, 4);
        reopened.shutdown().await.unwrap();
    });
}

#[test]
fn time_checkpoint_runs_with_an_open_stalled_body() {
    let workspace = Workspace::new();
    runtime().block_on(async {
        let (fixture, signal, release) = Fixture::gated(true, Phase::Checkpointed);
        let manager = DownloadManager::open_with(
            workspace.output(),
            ManagerConfig {
                checkpoint_bytes: 1024,
                checkpoint_interval: Duration::from_millis(30),
                ..Default::default()
            },
            worker::Source::Fixture(fixture),
        )
        .await
        .unwrap();
        let id = add(&manager, &workspace).await;
        manager.start(id).await.unwrap();
        reached(signal).await;
        let snapshot = manager.snapshot(id).await.unwrap();
        assert_eq!(snapshot.state, DownloadState::Downloading);
        assert_eq!(snapshot.durable_bytes, 4);
        assert_eq!(fs::read(partial(&workspace)).unwrap(), b"some");
        release.send(()).unwrap();
        manager.shutdown().await.unwrap();
    });
}

#[test]
fn store_rejects_a_queue_with_broad_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let workspace = Workspace::new();
    let directory = workspace.output();
    fs::create_dir(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
    runtime().block_on(async {
        assert!(matches!(
            DownloadManager::open(&directory, Default::default()).await,
            Err(ManagerError::PrivateStore)
        ));
    });
}

#[test]
fn killed_engine_reopens_at_its_last_synced_checkpoint() {
    const CHILD_ROOT: &str = "DM_QUEUE_CRASH_TEST_CHILD";
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        let root = PathBuf::from(root);
        runtime().block_on(async {
            let (fixture, signal, _stay_blocked) = Fixture::gated(true, Phase::Checkpointed);
            let manager = DownloadManager::open_with(
                root.join("store"),
                ManagerConfig {
                    checkpoint_bytes: 1,
                    ..Default::default()
                },
                worker::Source::Fixture(fixture),
            )
            .await
            .unwrap();
            let id = manager
                .add("http://example.invalid/child", root.join("destination"))
                .await
                .unwrap();
            manager.start(id).await.unwrap();
            reached(signal).await;
            assert_eq!(manager.snapshot(id).await.unwrap().durable_bytes, 4);
            fs::write(root.join("ready"), id.number().to_string()).unwrap();
            std::future::pending::<()>().await;
        });
        return;
    }

    struct ChildGuard(std::process::Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let workspace = Workspace::new();
    let root = workspace.output();
    fs::create_dir(&root).unwrap();
    let mut child = ChildGuard(
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "manager::tests::killed_engine_reopens_at_its_last_synced_checkpoint",
            ])
            .env(CHILD_ROOT, &root)
            .spawn()
            .unwrap(),
    );
    runtime().block_on(async {
        let id = tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                if let Ok(value) = fs::read_to_string(root.join("ready"))
                    && let Ok(number) = value.parse()
                {
                    break DownloadId::from_number(number).unwrap();
                }
                assert!(child.0.try_wait().unwrap().is_none());
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .unwrap();
        assert!(matches!(
            DownloadManager::open(root.join("store"), Default::default()).await,
            Err(ManagerError::AlreadyOpen)
        ));
        child.0.kill().unwrap();
        assert!(!child.0.wait().unwrap().success());
        let manager = DownloadManager::open(root.join("store"), Default::default())
            .await
            .unwrap();
        let snapshot = manager.snapshot(id).await.unwrap();
        assert_eq!(snapshot.state, DownloadState::Paused);
        assert_eq!((snapshot.durable_bytes, snapshot.written_bytes), (4, 4));
        assert!(!root.join("destination").exists());
        manager.shutdown().await.unwrap();
    });
}

fn interrupted(workspace: &Workspace, finalizing: bool) -> (DownloadId, PathBuf) {
    seed_partial(workspace, finalizing, None)
}

fn seed_partial(
    workspace: &Workspace,
    finalizing: bool,
    tag: Option<&str>,
) -> (DownloadId, PathBuf) {
    let mut store = Store::open(&workspace.output()).unwrap();
    let destination = bind_destination(&destination(workspace)).unwrap();
    let length = if finalizing { 4 } else { 8 };
    let id = store
        .add(
            "https://example.invalid/restore",
            destination.clone(),
            Some(length),
            None,
            3,
        )
        .unwrap();
    let generation = store.start(&store.get(id).unwrap(), 32, 64, false).unwrap();
    let key = Key { id, generation };
    let (mut stage, identity) = Stage::create_managed(&destination).unwrap();
    store.stage(key, identity, stage.digest()).unwrap();
    store
        .headers(
            key,
            Headers {
                url: "https://example.invalid/restore".into(),
                expected: Some(length),
                etag: tag.map(|tag| tag.as_bytes().to_vec()),
                last_modified: None,
            },
        )
        .unwrap();
    stage.write(b"four").unwrap();
    let digest = stage.checkpoint().unwrap();
    store
        .checkpoint(
            key,
            Checkpoint {
                received: 4,
                written: 4,
                digest,
            },
            finalizing,
        )
        .unwrap();
    if finalizing {
        let digest = stage.verify(4, None).unwrap();
        let (_, intent) = stage.prepare_publication(4, digest).unwrap();
        store.verified(key, digest, &intent).unwrap();
    }
    (id, partial(workspace))
}

async fn open_script(workspace: &Workspace, script: Script, retries: u32) -> DownloadManager {
    DownloadManager::open_with(
        workspace.output(),
        ManagerConfig {
            checkpoint_bytes: 1,
            retry: RetryPolicy {
                max_retries: retries,
                base_delay: Duration::from_millis(2),
                max_delay: Duration::from_secs(2),
            },
            ..Default::default()
        },
        worker::Source::Script(script),
    )
    .await
    .unwrap()
}

fn part(offset: u64, range: &str, bytes: &[u8]) -> Step {
    step(
        Some(offset),
        "206 Partial Content",
        &format!(
            "ETag: \"v1\"\r\nContent-Range: {range}\r\nContent-Length: {}\r\n",
            bytes.len()
        ),
        bytes,
    )
}

#[test]
fn paused_prefix_continues_in_order_across_short_ranges_and_reopen() {
    for reopen in [false, true] {
        let workspace = Workspace::new();
        runtime().block_on(async {
            let (mut first, signal, release) = Fixture::gated(true, Phase::Wrote);
            first.raw = Arc::new(response(
                "200 OK",
                "ETag: \"v1\"\r\nContent-Length: 8\r\n",
                b"four",
            ));
            let (mut last_fixture, last_signal, last_release) =
                Fixture::gated(false, Phase::BeforeGrant);
            last_fixture.raw = part(6, "bytes 6-7/8", b"en").fixture.raw;
            let script = Script::new(vec![
                Step {
                    fixture: first,
                    offset: None,
                    effective: None,
                },
                part(4, "bytes 4-5/8", b"te"),
                Step {
                    fixture: last_fixture,
                    offset: Some(6),
                    effective: None,
                },
            ]);
            let mut manager = open_script(&workspace, script.clone(), 3).await;
            let id = add(&manager, &workspace).await;
            manager.start(id).await.unwrap();
            reached(signal).await;
            let pending = manager
                .submit(|reply| Message::Stop(id, Stop::Pause, reply))
                .unwrap();
            assert_eq!(
                manager.snapshot(id).await.unwrap().state,
                DownloadState::Pausing
            );
            release.send(()).unwrap();
            assert_eq!(pending.await.unwrap().unwrap().durable_bytes, 4);
            if reopen {
                manager.shutdown().await.unwrap();
                manager = open_script(&workspace, script.clone(), 3).await;
            }
            let resumed = manager.resume(id).await.unwrap();
            assert_eq!(resumed.initial_durable_bytes, 4);
            assert_eq!(resumed.newly_received_bytes, 0);
            assert!(resumed.bytes_per_second.is_none());
            reached(last_signal).await;
            assert!(matches!(
                manager.resume(id).await,
                Err(ManagerError::InvalidState(DownloadState::Verifying))
            ));
            let (ack, answer) = mpsc::sync_channel(1);
            manager
                .control
                .0
                .send(Message::Worker(
                    Key {
                        id,
                        generation: resumed.generation - 1,
                    },
                    Event::Verified(
                        [0; 32],
                        PublicationIdentity {
                            directory: workspace.output(),
                            token: "0".repeat(32),
                            file: [1; 16],
                            file_birth: [0; 16],
                            directory_birth: [0; 16],
                        },
                    ),
                    ack,
                ))
                .unwrap();
            assert!(matches!(
                answer.recv_timeout(Duration::from_secs(2)).unwrap(),
                Err(ManagerError::StaleGeneration)
            ));
            last_release.send(()).unwrap();
            let final_state = state(&manager, id, DownloadState::Completed).await;
            assert_eq!(
                (
                    final_state.initial_durable_bytes,
                    final_state.newly_received_bytes,
                    final_state.durable_bytes
                ),
                (4, 4, 8)
            );
            assert_eq!(fs::read(final_state.destination).unwrap(), b"fourteen");
            assert_eq!(*script.seen.lock().unwrap(), vec![None, Some(4), Some(6)]);
            manager.shutdown().await.unwrap();
        });
    }
}

#[test]
fn unsafe_or_unsupported_continuations_start_a_new_empty_generation() {
    for scenario in [
        "missing",
        "weak",
        "changed",
        "omitted_on_206",
        "ignored",
        "unsatisfiable",
        "redirect",
        "different_effective_url",
    ] {
        let workspace = Workspace::new();
        let tag = match scenario {
            "missing" => None,
            "weak" => Some("W/\"v1\""),
            _ => Some("\"v1\""),
        };
        let (id, old) = seed_partial(&workspace, false, tag);
        runtime().block_on(async {
            let mut steps = Vec::new();
            match scenario {
                "changed" => steps.push(step(
                    Some(4),
                    "206 Partial Content",
                    "ETag: \"v2\"\r\nContent-Range: bytes 4-7/8\r\nContent-Length: 4\r\n",
                    b"tail",
                )),
                "omitted_on_206" => steps.push(step(
                    Some(4),
                    "206 Partial Content",
                    "Content-Range: bytes 4-7/8\r\nContent-Length: 4\r\n",
                    b"tail",
                )),
                "ignored" => steps.push(step(
                    Some(4),
                    "200 OK",
                    "Content-Length: 8\r\n",
                    b"ignored!",
                )),
                "unsatisfiable" => steps.push(step(
                    Some(4),
                    "416 Range Not Satisfiable",
                    "Content-Range: bytes */4\r\nContent-Length: 0\r\n",
                    b"",
                )),
                "redirect" => steps.push(step(
                    Some(4),
                    "302 Found",
                    "Location: https://example.invalid/changed\r\nContent-Length: 0\r\n",
                    b"",
                )),
                "different_effective_url" => {
                    let mut other = part(4, "bytes 4-7/8", b"tail");
                    other.effective = Some("https://example.invalid/different");
                    steps.push(other);
                }
                _ => (),
            }
            steps.push(step(
                None,
                "200 OK",
                "ETag: \"v2\"\r\nContent-Length: 8\r\n",
                b"replaced",
            ));
            let script = Script::new(steps);
            let manager = open_script(&workspace, script.clone(), 0).await;
            let resumed = manager.resume(id).await.unwrap();
            let completed = state(&manager, id, DownloadState::Completed).await;
            assert_eq!(completed.generation, resumed.generation + 1);
            assert_eq!(completed.initial_durable_bytes, 0);
            assert_eq!(completed.newly_received_bytes, 8);
            assert_eq!(fs::read(completed.destination).unwrap(), b"replaced");
            assert!(!old.exists());
            assert!(script.remaining.lock().unwrap().is_empty());
            manager.shutdown().await.unwrap();
        });
    }
}

#[test]
fn malformed_or_inconsistent_ranges_cannot_modify_the_prefix() {
    for range in [
        "bytes 3-7/8",
        "bytes 5-7/8",
        "bytes 4-7/9",
        "bytes 4-3/8",
        "bytes 4-8/8",
        "bytes 4-7/*",
        "bytes 4-18446744073709551615/8",
        "octets 4-7/8",
    ] {
        let workspace = Workspace::new();
        let (id, path) = seed_partial(&workspace, false, Some("\"v1\""));
        let script = Script::new(vec![part(4, range, b"teen")]);
        runtime().block_on(async {
            let manager = open_script(&workspace, script, 3).await;
            manager.resume(id).await.unwrap();
            let failed = state(&manager, id, DownloadState::Failed).await;
            assert_eq!(failed.retry_count, 0);
            assert_eq!(fs::read(&path).unwrap(), b"four");
            assert!(!destination(&workspace).exists());
            manager.shutdown().await.unwrap();
        });
    }
}

#[test]
fn interrupted_bodies_keep_only_verified_progress_for_retry() {
    let workspace = Workspace::new();
    let script = Script::new(vec![
        step(
            None,
            "200 OK",
            "ETag: \"v1\"\r\nContent-Length: 8\r\n",
            b"fo",
        ),
        step(
            Some(2),
            "206 Partial Content",
            "ETag: \"v1\"\r\nContent-Range: bytes 2-7/8\r\nContent-Length: 6\r\n",
            b"ur",
        ),
        part(4, "bytes 4-7/8", b"teen"),
    ]);
    runtime().block_on(async {
        let manager = open_script(&workspace, script.clone(), 2).await;
        let id = add(&manager, &workspace).await;
        manager.start(id).await.unwrap();
        let completed = state(&manager, id, DownloadState::Completed).await;
        assert_eq!(completed.retry_count, 2);
        assert_eq!(completed.initial_durable_bytes, 4);
        assert_eq!(fs::read(completed.destination).unwrap(), b"fourteen");
        assert_eq!(*script.seen.lock().unwrap(), [None, Some(2), Some(4)]);
        manager.shutdown().await.unwrap();
    });
}

#[test]
fn retry_exhaustion_and_permanent_http_status_keep_the_budget() {
    for (status, expected_retries) in [("503 Unavailable", 2), ("403 Forbidden", 0)] {
        let workspace = Workspace::new();
        let script = Script::new(
            (0..=expected_retries)
                .map(|_| step(None, status, "Content-Length: 0\r\n", b""))
                .collect(),
        );
        runtime().block_on(async {
            let manager = open_script(&workspace, script.clone(), 2).await;
            let id = add(&manager, &workspace).await;
            manager.start(id).await.unwrap();
            assert_eq!(
                state(&manager, id, DownloadState::Failed).await.retry_count,
                expected_retries
            );
            assert_eq!(
                script.seen.lock().unwrap().len(),
                expected_retries as usize + 1
            );
            assert!(!destination(&workspace).exists());
            manager.shutdown().await.unwrap();
        });
    }
}

#[test]
fn retry_after_backoff_can_be_paused_reopened_and_cancelled() {
    let workspace = Workspace::new();
    let script = Script::new(vec![step(
        None,
        "429 Too Many Requests",
        "Retry-After: 8\r\nContent-Length: 0\r\n",
        b"",
    )]);
    let config = ManagerConfig {
        retry: RetryPolicy {
            max_delay: Duration::from_secs(8),
            ..Default::default()
        },
        ..Default::default()
    };
    runtime().block_on(async {
        let manager = DownloadManager::open_with(
            workspace.output(),
            config.clone(),
            worker::Source::Script(script.clone()),
        )
        .await
        .unwrap();
        let id = add(&manager, &workspace).await;
        manager.start(id).await.unwrap();
        let retrying = state(&manager, id, DownloadState::Retrying).await;
        let due = retrying.retry_at_ms.unwrap();
        assert!(due >= retrying.updated_at_ms + 7900);
        assert_eq!(
            manager.pause(id).await.unwrap().state,
            DownloadState::Paused
        );
        manager.shutdown().await.unwrap();
        let reopened = DownloadManager::open_with(
            workspace.output(),
            config,
            worker::Source::Script(script.clone()),
        )
        .await
        .unwrap();
        let resumed = reopened.resume(id).await.unwrap();
        assert_eq!(resumed.state, DownloadState::Retrying);
        assert_eq!(resumed.retry_at_ms, Some(due));
        assert_eq!(resumed.retry_count, 1);
        assert_eq!(
            reopened.cancel(id).await.unwrap().state,
            DownloadState::Cancelled
        );
        assert_eq!(script.seen.lock().unwrap().len(), 1);
        assert!(!destination(&workspace).exists());
        reopened.shutdown().await.unwrap();
    });
}

#[test]
fn retry_with_changed_representation_cannot_mix_prefixes_or_restart_indefinitely() {
    let workspace = Workspace::new();
    let script = Script::new(vec![
        step(
            None,
            "200 OK",
            "ETag: \"v1\"\r\nContent-Length: 8\r\n",
            b"four",
        ),
        step(
            Some(4),
            "206 Partial Content",
            "ETag: \"v2\"\r\nContent-Range: bytes 4-7/8\r\nContent-Length: 4\r\n",
            b"tail",
        ),
        step(
            None,
            "200 OK",
            "ETag: \"v1\"\r\nContent-Length: 8\r\n",
            b"diff",
        ),
        step(
            Some(4),
            "416 Range Not Satisfiable",
            "Content-Range: bytes */4\r\nContent-Length: 0\r\n",
            b"",
        ),
    ]);
    runtime().block_on(async {
        let manager = open_script(&workspace, script.clone(), 3).await;
        let id = add(&manager, &workspace).await;
        manager.start(id).await.unwrap();
        let failed = state(&manager, id, DownloadState::Failed).await;
        assert_eq!(
            failed.error_category.as_deref(),
            Some("representation_changed")
        );
        assert_eq!(failed.retry_count, 2);
        assert_eq!(fs::read(partial(&workspace)).unwrap(), b"diff");
        assert!(!destination(&workspace).exists());
        assert_eq!(*script.seen.lock().unwrap(), [None, Some(4), None, Some(4)]);
        manager.shutdown().await.unwrap();
    });
}

#[test]
fn resumed_file_requires_trusted_full_digest_even_with_exact_length() {
    use sha2::{Digest, Sha256};
    let workspace = Workspace::new();
    let (id, _) = seed_partial(&workspace, false, Some("\"v1\""));
    let connection = rusqlite::Connection::open(workspace.output().join("queue.sqlite")).unwrap();
    let digest: [u8; 32] = Sha256::digest(b"fourteen").into();
    connection
        .execute("UPDATE downloads SET trusted_sha256=?1", [digest])
        .unwrap();
    drop(connection);
    let script = Script::new(vec![part(4, "bytes 4-7/8", b"typo")]);
    runtime().block_on(async {
        let manager = open_script(&workspace, script, 3).await;
        manager.resume(id).await.unwrap();
        let failed = state(&manager, id, DownloadState::Failed).await;
        assert_eq!(failed.error_category.as_deref(), Some("integrity"));
        assert_eq!(failed.retry_count, 0);
        assert_eq!(failed.durable_bytes, 8);
        assert!(!destination(&workspace).exists());
        manager.shutdown().await.unwrap();
    });
}

#[test]
fn clean_eof_saved_before_pause_allows_readback_without_a_new_request() {
    let workspace = Workspace::new();
    let (fixture, signal, release) = Fixture::gated(false, Phase::BeforeGrant);
    let script = Script::new(vec![Step {
        fixture,
        offset: None,
        effective: None,
    }]);
    runtime().block_on(async {
        let manager = open_script(&workspace, script.clone(), 0).await;
        let id = add(&manager, &workspace).await;
        manager.start(id).await.unwrap();
        reached(signal).await;
        let paused = manager
            .submit(|reply| Message::Stop(id, Stop::Pause, reply))
            .unwrap();
        assert_eq!(
            manager.snapshot(id).await.unwrap().state,
            DownloadState::Pausing
        );
        release.send(()).unwrap();
        assert_eq!(paused.await.unwrap().unwrap().state, DownloadState::Paused);
        manager.shutdown().await.unwrap();
        let reopened = open_script(&workspace, script.clone(), 0).await;
        reopened.resume(id).await.unwrap();
        let complete = state(&reopened, id, DownloadState::Completed).await;
        assert_eq!(complete.newly_received_bytes, 0);
        assert_eq!(fs::read(complete.destination).unwrap(), payload());
        assert_eq!(*script.seen.lock().unwrap(), [None]);
        reopened.shutdown().await.unwrap();
    });
}

#[test]
fn matching_size_and_416_without_clean_eof_force_a_fresh_transfer() {
    let workspace = Workspace::new();
    let script = Script::new(vec![
        step(
            None,
            "200 OK",
            "ETag: \"v1\"\r\nTransfer-Encoding: chunked\r\n",
            b"8\r\noriginal\r\n",
        ),
        step(
            Some(8),
            "416 Range Not Satisfiable",
            "Content-Range: bytes */8\r\nContent-Length: 0\r\n",
            b"",
        ),
        step(None, "200 OK", "Content-Length: 8\r\n", b"replaced"),
    ]);
    runtime().block_on(async {
        let manager = DownloadManager::open_with(
            workspace.output(),
            ManagerConfig {
                transfer: DownloadConfig {
                    trusted_length: Some(8),
                    ..Default::default()
                },
                retry: RetryPolicy {
                    base_delay: Duration::from_millis(2),
                    ..Default::default()
                },
                max_staging_bytes: 8,
                ..Default::default()
            },
            worker::Source::Script(script.clone()),
        )
        .await
        .unwrap();
        let id = add(&manager, &workspace).await;
        manager.start(id).await.unwrap();
        let completed = state(&manager, id, DownloadState::Completed).await;
        assert_eq!(*script.seen.lock().unwrap(), [None, Some(8), None]);
        assert_eq!(completed.initial_durable_bytes, 0);
        assert_eq!(fs::read(completed.destination).unwrap(), b"replaced");
        manager.shutdown().await.unwrap();
    });
}

#[test]
fn reopen_truncates_only_uncommitted_tail_and_preserves_unknown_or_changed_data() {
    for scenario in [
        "tail",
        "short",
        "tampered",
        "replacement",
        "symlink",
        "finalizing",
    ] {
        let workspace = Workspace::new();
        let (id, path) = interrupted(&workspace, scenario == "finalizing");
        let mut moved = None;
        match scenario {
            "tail" => fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(b"extra")
                .unwrap(),
            "short" => fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_len(2)
                .unwrap(),
            "tampered" => fs::write(&path, b"fake").unwrap(),
            "replacement" | "symlink" => {
                let original = path.with_extension("moved");
                fs::rename(&path, &original).unwrap();
                if scenario == "replacement" {
                    fs::write(&path, b"fake").unwrap();
                } else {
                    std::os::unix::fs::symlink(&original, &path).unwrap();
                }
                moved = Some(original);
            }
            "finalizing" => fs::write(destination(&workspace), b"candidate").unwrap(),
            _ => unreachable!(),
        }
        let before = fs::read(&path).unwrap();
        runtime().block_on(async {
            let manager = open(&workspace, Fixture::new(true)).await;
            let restored = manager.snapshot(id).await.unwrap();
            if scenario == "tail" {
                assert_eq!(restored.state, DownloadState::Paused);
                assert_eq!(fs::read(&path).unwrap(), b"four");
            } else {
                assert_eq!(restored.state, DownloadState::Failed, "{scenario}");
                assert_eq!(fs::read(&path).unwrap(), before);
            }
            if scenario == "finalizing" {
                assert_eq!(
                    restored.error_category.as_deref(),
                    Some("publication_uncertain")
                );
                assert_eq!(fs::read(destination(&workspace)).unwrap(), b"candidate");
            }
            if let Some(moved) = moved {
                assert_eq!(fs::read(moved).unwrap(), b"four");
            }
            manager.shutdown().await.unwrap();
        });
    }
}

#[test]
fn injected_checkpoint_database_failure_stops_engine_and_retains_last_commit() {
    let workspace = Workspace::new();
    runtime().block_on(async {
        let (fixture, signal, release) = Fixture::gated(true, Phase::Wrote);
        let manager = open(&workspace, fixture).await;
        let id = add(&manager, &workspace).await;
        manager.start(id).await.unwrap();
        reached(signal).await;
        assert_eq!(manager.snapshot(id).await.unwrap().durable_bytes, 0);
        let db = rusqlite::Connection::open(workspace.output().join("queue.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TRIGGER injected_failure BEFORE UPDATE OF durable_bytes ON download_attempts
            BEGIN SELECT RAISE(ABORT,'injected'); END",
        )
        .unwrap();
        let finished = manager
            .submit(|reply| Message::Shutdown(Some(reply)))
            .unwrap();
        assert_eq!(
            manager.snapshot(id).await.unwrap().state,
            DownloadState::Pausing
        );
        release.send(()).unwrap();
        assert!(matches!(
            finished.await.unwrap(),
            Err(ManagerError::Database)
        ));
        assert_eq!(
            db.query_row("SELECT durable_bytes FROM download_attempts", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(fs::read(partial(&workspace)).unwrap(), b"some");
        db.execute_batch("DROP TRIGGER injected_failure").unwrap();
        drop(db);
        let reopened = open(&workspace, Fixture::new(true)).await;
        assert_eq!(
            reopened.snapshot(id).await.unwrap().state,
            DownloadState::Paused
        );
        assert_eq!(fs::metadata(partial(&workspace)).unwrap().len(), 0);
        reopened.shutdown().await.unwrap();
    });
}

#[test]
fn replaced_active_stage_fails_cancellation_without_removing_the_replacement() {
    let workspace = Workspace::new();
    runtime().block_on(async {
        let (fixture, signal, release) = Fixture::gated(true, Phase::Wrote);
        let manager = open(&workspace, fixture).await;
        let id = add(&manager, &workspace).await;
        manager.start(id).await.unwrap();
        reached(signal).await;
        let path = partial(&workspace);
        let saved = path.with_extension("saved");
        fs::rename(&path, &saved).unwrap();
        fs::write(&path, b"not ours").unwrap();
        let pending = manager
            .submit(|reply| Message::Stop(id, Stop::Cancel, reply))
            .unwrap();
        assert_eq!(
            manager.snapshot(id).await.unwrap().state,
            DownloadState::Pausing
        );
        release.send(()).unwrap();
        assert_eq!(pending.await.unwrap().unwrap().state, DownloadState::Failed);
        assert_eq!(fs::read(path).unwrap(), b"not ours");
        assert_eq!(fs::read(saved).unwrap(), b"some");
        manager.shutdown().await.unwrap();
    });
}
