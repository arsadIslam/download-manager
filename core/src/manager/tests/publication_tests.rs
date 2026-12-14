use super::*;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::Path;
use std::process::{Child, Command, Stdio};

const CHILD_ROOT: &str = "DM_P16_TEST_ROOT";
const CHILD_PHASE: &str = "DM_P16_TEST_PHASE";
const CHILD_READY: &str = "p16-child-at-barrier";

fn staging(root: &Path) -> PathBuf {
    root.join(".download-manager-staging")
}

fn entries(root: &Path) -> Vec<PathBuf> {
    fs::read_dir(staging(root))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect()
}

fn database(workspace: &Workspace) -> rusqlite::Connection {
    rusqlite::Connection::open(workspace.output().join("queue.sqlite")).unwrap()
}

fn job_id() -> DownloadId {
    DownloadId::from_number(1).unwrap()
}

fn root(workspace: &Workspace) -> PathBuf {
    workspace.output().parent().unwrap().to_owned()
}

fn publish_state(workspace: &Workspace) -> (String, i64, i64) {
    database(workspace)
        .query_row(
            "SELECT state, (SELECT count(*) FROM publication_intents),
                (SELECT count(*) FROM destination_claims) FROM downloads WHERE id=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn kill_at(test: &str, root: &Path, phase: &str) {
    let mut child = ChildGuard(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env(CHILD_ROOT, root)
            .env(CHILD_PHASE, phase)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = child.0.stdout.take().unwrap();
    let (arrived, ready) = mpsc::channel();
    let output = thread::spawn(move || {
        for line in BufReader::new(stdout)
            .lines()
            .map_while(std::result::Result::ok)
        {
            if line == CHILD_READY {
                let _ = arrived.send(());
            }
        }
    });
    ready
        .recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|error| {
            panic!("child could not reach {phase}: {error}");
        });
    child.0.kill().unwrap();
    assert!(!child.0.wait().unwrap().success());
    output.join().unwrap();
}

async fn start_child(root: PathBuf, phase: Phase, recovery: bool) {
    let (fixture, signal, _keep_blocked) = Fixture::gated(false, phase);
    let start = tokio::spawn(async move {
        let manager = DownloadManager::open_with(
            root.join("output"),
            ManagerConfig {
                checkpoint_bytes: 1,
                ..Default::default()
            },
            worker::Source::Fixture(fixture),
        )
        .await
        .unwrap();
        if !recovery {
            let id = manager
                .add("https://example.invalid/p16", root.join("download.bin"))
                .await
                .unwrap();
            manager.start(id).await.unwrap();
        }
        std::future::pending::<()>().await;
    });
    reached(signal).await;
    println!("{CHILD_READY}");
    std::io::stdout().flush().unwrap();
    start.await.unwrap();
}

fn run_publication_child(root: PathBuf, label: &str) {
    let (phase, recovery) = match label {
        "before-intent" => (Phase::BeforeGrant, false),
        "prepared-before-intent" => (Phase::Prepared, false),
        "after-intent" => (Phase::AfterGrant, false),
        "after-rename" => (Phase::AfterPublish, false),
        "before-completed" => (Phase::BeforeCompleted, false),
        "after-completed" => (Phase::AfterCompleted, false),
        "recovery-after-rename" => (Phase::RecoveryPublished, true),
        "recovery-after-stage-cleanup" => (Phase::RecoveryCleanedStage, true),
        "recovery-after-anchor-cleanup" => (Phase::CleanupRemovedAnchor, true),
        _ => panic!("unexpected crash barrier"),
    };
    runtime().block_on(start_child(root, phase, recovery));
}

const PUBLICATION_TEST: &str =
    "manager::tests::publication_tests::publication_survives_every_commit_boundary";

#[test]
fn publication_survives_every_commit_boundary() {
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        run_publication_child(PathBuf::from(root), &std::env::var(CHILD_PHASE).unwrap());
        return;
    }
    for (phase, expected, intent, link_count) in [
        ("before-intent", "verifying", 0, None),
        ("prepared-before-intent", "verifying", 0, None),
        ("after-intent", "finalizing", 1, None),
        ("after-rename", "finalizing", 1, Some(2)),
        ("before-completed", "finalizing", 1, Some(2)),
        ("after-completed", "completed", 1, Some(2)),
    ] {
        let workspace = Workspace::new();
        let target = destination(&workspace);
        kill_at(PUBLICATION_TEST, &root(&workspace), phase);
        assert_eq!(
            publish_state(&workspace),
            (expected.to_owned(), intent, 1),
            "{phase}"
        );
        let previous_inode = if let Some(links) = link_count {
            let metadata = fs::metadata(&target).unwrap();
            assert_eq!(metadata.nlink(), links);
            assert_ne!(
                metadata.ino(),
                fs::metadata(partial(&workspace)).unwrap().ino()
            );
            assert_eq!(fs::read(&target).unwrap(), payload());
            Some(metadata.ino())
        } else {
            assert!(!target.exists());
            None
        };
        let mut abandoned = if phase == "prepared-before-intent" {
            entries(&root(&workspace))
                .into_iter()
                .filter(|path| path.extension().unwrap() != "part")
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        if phase == "prepared-before-intent" {
            assert_eq!(abandoned.len(), 2);
        }
        abandoned.sort();
        runtime().block_on(async {
            let no_network = Script::new(vec![]);
            let manager = open_script(&workspace, no_network.clone(), 0).await;
            if intent == 0 {
                let paused = manager.snapshot(job_id()).await.unwrap();
                assert_eq!(paused.state, DownloadState::Paused);
                assert_eq!(paused.durable_bytes, payload().len() as u64);
                manager.resume(job_id()).await.unwrap();
            }
            let completed = state(&manager, job_id(), DownloadState::Completed).await;
            assert!(completed.publication_warning.is_none());
            assert_eq!(fs::read(&target).unwrap(), payload());
            assert_eq!(fs::metadata(&target).unwrap().nlink(), 1);
            assert_eq!(fs::metadata(&target).unwrap().mode() & 0o777, 0o600);
            if let Some(previous_inode) = previous_inode {
                assert_eq!(fs::metadata(&target).unwrap().ino(), previous_inode);
            }
            let mut remaining = entries(&root(&workspace));
            remaining.sort();
            assert_eq!(remaining, abandoned);
            assert!(no_network.seen.lock().unwrap().is_empty());
            manager.shutdown().await.unwrap();
            let reopened = open_script(&workspace, no_network, 0).await;
            assert_eq!(
                reopened.snapshot(job_id()).await.unwrap().state,
                DownloadState::Completed
            );
            reopened.shutdown().await.unwrap();
        });
        assert_eq!(publish_state(&workspace), ("completed".into(), 1, 0));
    }
}

#[test]
fn interrupted_reconciliation_is_idempotent() {
    for (first, second) in [
        ("after-intent", "recovery-after-rename"),
        ("after-completed", "recovery-after-stage-cleanup"),
        ("after-completed", "recovery-after-anchor-cleanup"),
    ] {
        let workspace = Workspace::new();
        let root = root(&workspace);
        kill_at(PUBLICATION_TEST, &root, first);
        kill_at(PUBLICATION_TEST, &root, second);
        let target = destination(&workspace);
        let inode = fs::metadata(&target).unwrap().ino();
        if second == "recovery-after-rename" {
            assert_eq!(publish_state(&workspace), ("finalizing".into(), 1, 1));
        } else {
            assert_eq!(publish_state(&workspace), ("completed".into(), 1, 1));
        }
        for _ in 0..2 {
            runtime().block_on(async {
                let manager = open_script(&workspace, Script::new(vec![]), 0).await;
                let snapshot = manager.snapshot(job_id()).await.unwrap();
                assert_eq!(snapshot.state, DownloadState::Completed);
                assert!(snapshot.publication_warning.is_none());
                assert_eq!(fs::metadata(&target).unwrap().ino(), inode);
                assert_eq!(fs::read(&target).unwrap(), payload());
                assert!(entries(&root).is_empty());
                manager.shutdown().await.unwrap();
            });
        }
    }
}

#[test]
fn reconciliation_preserves_unknown_files_and_never_republishes_missing_output() {
    for (phase, alteration) in [
        ("after-intent", "missing-stage"),
        ("after-intent", "modified-stage"),
        ("after-intent", "replaced-stage"),
        ("after-intent", "replaced-anchor"),
        ("after-intent", "matching-destination"),
        ("after-intent", "dangling-symlink"),
        ("after-rename", "missing-destination"),
        ("after-rename", "modified-destination"),
        ("after-rename", "replaced-destination"),
        ("after-completed", "replaced-destination"),
        ("after-completed", "replaced-stage"),
        ("after-completed", "missing-destination"),
    ] {
        let workspace = Workspace::new();
        let root = root(&workspace);
        let target = destination(&workspace);
        kill_at(PUBLICATION_TEST, &root, phase);
        let stage = partial(&workspace);
        let original_stage = stage.with_extension("external-stage");
        let original_target = target.with_extension("external-target");
        let unrelated = root.join("unrelated");
        match alteration {
            "missing-stage" => fs::remove_file(&stage).unwrap(),
            "modified-stage" => fs::write(&stage, vec![0x42; payload().len()]).unwrap(),
            "replaced-stage" => {
                fs::rename(&stage, &original_stage).unwrap();
                fs::write(&stage, payload()).unwrap();
            }
            "replaced-anchor" => {
                let anchor = entries(&root)
                    .into_iter()
                    .find(|path| path.extension().unwrap() == "anchor")
                    .unwrap();
                fs::rename(&anchor, anchor.with_extension("external-anchor")).unwrap();
                fs::write(anchor, payload()).unwrap();
            }
            "matching-destination" => fs::write(&target, payload()).unwrap(),
            "dangling-symlink" => symlink(&unrelated, &target).unwrap(),
            "missing-destination" => fs::remove_file(&target).unwrap(),
            "modified-destination" => fs::write(&target, vec![0x42; payload().len()]).unwrap(),
            "replaced-destination" => {
                fs::rename(&target, &original_target).unwrap();
                fs::write(&target, payload()).unwrap();
            }
            _ => unreachable!(),
        }
        let saved: Vec<_> = entries(&root)
            .into_iter()
            .map(|path| {
                (
                    fs::metadata(&path).unwrap().ino(),
                    fs::read(&path).unwrap(),
                    path,
                )
            })
            .collect();
        let target_inode = fs::symlink_metadata(&target)
            .ok()
            .map(|metadata| metadata.ino());
        for _ in 0..2 {
            runtime().block_on(async {
                let manager = open_script(&workspace, Script::new(vec![]), 0).await;
                let snapshot = manager.snapshot(job_id()).await.unwrap();
                if phase == "after-completed" {
                    assert_eq!(snapshot.state, DownloadState::Completed, "{alteration}");
                    assert_eq!(
                        snapshot.publication_warning.as_deref(),
                        Some("publication_cleanup_uncertain")
                    );
                } else {
                    assert_eq!(snapshot.state, DownloadState::Failed, "{alteration}");
                    assert_eq!(
                        snapshot.error_category.as_deref(),
                        Some("publication_uncertain")
                    );
                }
                assert_eq!(
                    fs::symlink_metadata(&target)
                        .ok()
                        .map(|metadata| metadata.ino()),
                    target_inode
                );
                assert!(!unrelated.exists());
                for (inode, data, path) in &saved {
                    assert_eq!(fs::metadata(path).unwrap().ino(), *inode);
                    assert_eq!(&fs::read(path).unwrap(), data);
                }
                manager.shutdown().await.unwrap();
            });
        }
    }
}

#[test]
fn managed_publication_preserves_racing_file_and_symlink() {
    for dangling in [false, true] {
        let workspace = Workspace::new();
        let target = destination(&workspace);
        let sibling = target.with_extension("sibling");
        runtime().block_on(async {
            let (fixture, signal, release) = Fixture::gated(false, Phase::AfterGrant);
            let manager = open(&workspace, fixture).await;
            let id = add(&manager, &workspace).await;
            manager.start(id).await.unwrap();
            reached(signal).await;
            if dangling {
                symlink(&sibling, &target).unwrap();
            } else {
                fs::write(&target, b"another writer").unwrap();
            }
            release.send(()).unwrap();
            let failed = state(&manager, id, DownloadState::Failed).await;
            assert_eq!(
                failed.error_category.as_deref(),
                Some("destination_conflict")
            );
            assert!(!sibling.exists());
            if dangling {
                assert_eq!(fs::read_link(&target).unwrap(), sibling);
            } else {
                assert_eq!(fs::read(&target).unwrap(), b"another writer");
            }
            manager.shutdown().await.unwrap();
        });
    }
}

#[test]
fn destination_claim_survives_restart_and_releases_on_cancel() {
    let workspace = Workspace::new();
    let (id, _) = seed_partial(&workspace, false, Some("\"v1\""));
    runtime().block_on(async {
        let manager = open(&workspace, Fixture::new(true)).await;
        let other = add(&manager, &workspace).await;
        assert!(matches!(
            manager.start(other).await,
            Err(ManagerError::DestinationClaimed)
        ));
        assert_eq!(
            manager.snapshot(other).await.unwrap().state,
            DownloadState::Queued
        );
        manager.shutdown().await.unwrap();

        let (fixture, signal, release) = Fixture::gated(true, Phase::Wrote);
        let manager = open(&workspace, fixture).await;
        assert!(matches!(
            manager.start(other).await,
            Err(ManagerError::DestinationClaimed)
        ));
        assert_eq!(
            manager.cancel(id).await.unwrap().state,
            DownloadState::Cancelled
        );
        manager.start(other).await.unwrap();
        reached(signal).await;
        assert_eq!(publish_state(&workspace).2, 1);
        release.send(()).unwrap();
        manager.cancel(other).await.unwrap();
        assert_eq!(publish_state(&workspace).2, 0);
        assert!(!destination(&workspace).exists());
        manager.shutdown().await.unwrap();
    });
}

#[test]
fn live_publication_stays_bound_to_the_renamed_directory() {
    let workspace = Workspace::new();
    let chosen = root(&workspace).join("selected");
    let moved = chosen.with_file_name("moved");
    fs::create_dir(&chosen).unwrap();
    runtime().block_on(async {
        let (fixture, signal, release) = Fixture::gated(false, Phase::AfterGrant);
        let manager = open(&workspace, fixture).await;
        let id = manager
            .add("http://example.invalid/moved", chosen.join("data"))
            .await
            .unwrap();
        manager.start(id).await.unwrap();
        reached(signal).await;
        fs::rename(&chosen, &moved).unwrap();
        fs::create_dir(&chosen).unwrap();
        fs::write(chosen.join("data"), b"replacement directory").unwrap();
        release.send(()).unwrap();
        let completed = state(&manager, id, DownloadState::Completed).await;
        assert_eq!(
            completed.destination,
            fs::canonicalize(&moved).unwrap().join("data")
        );
        assert_eq!(fs::read(&completed.destination).unwrap(), payload());
        assert_eq!(
            fs::read(chosen.join("data")).unwrap(),
            b"replacement directory"
        );
        assert!(entries(&moved).is_empty());
        manager.shutdown().await.unwrap();
    });
}

#[test]
fn startup_refuses_unavailable_or_replaced_destination_directories() {
    for scenario in ["renamed", "replaced", "symlink", "removed"] {
        let workspace = Workspace::new();
        let chosen = root(&workspace).join("selected");
        let moved = chosen.with_file_name("moved");
        fs::create_dir(&chosen).unwrap();
        runtime().block_on(async {
            let mut fixture = Fixture::new(false);
            fixture.failure = Some(Phase::PublicationSync);
            let manager = open(&workspace, fixture).await;
            let id = manager
                .add("http://example.invalid/startup", chosen.join("data"))
                .await
                .unwrap();
            manager.start(id).await.unwrap();
            wait_sync_pending(&manager, id).await;
            manager.shutdown().await.unwrap();
            if scenario == "removed" {
                fs::remove_dir_all(&chosen).unwrap();
            } else {
                fs::rename(&chosen, &moved).unwrap();
            }
            if scenario == "replaced" {
                fs::create_dir(&chosen).unwrap();
                fs::write(chosen.join("data"), payload()).unwrap();
            } else if scenario == "symlink" {
                symlink(&moved, &chosen).unwrap();
            }
            let manager = open_script(&workspace, Script::new(vec![]), 0).await;
            let snapshot = manager.snapshot(id).await.unwrap();
            assert_eq!(snapshot.state, DownloadState::Failed, "{scenario}");
            assert_eq!(
                snapshot.error_category.as_deref(),
                Some("publication_uncertain")
            );
            if scenario != "removed" {
                assert_eq!(fs::read(moved.join("data")).unwrap(), payload());
                assert_eq!(entries(&moved).len(), 2);
            }
            if scenario == "replaced" {
                assert_eq!(fs::read(chosen.join("data")).unwrap(), payload());
                assert!(!staging(&chosen).exists());
            }
            manager.shutdown().await.unwrap();
        });
    }
}

async fn wait_sync_pending(manager: &DownloadManager, id: DownloadId) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snapshot = manager.snapshot(id).await.unwrap();
            if snapshot.publication_warning.as_deref() == Some("publication_sync_pending") {
                assert_eq!(snapshot.state, DownloadState::Finalizing);
                break;
            }
            assert_ne!(snapshot.state, DownloadState::Failed);
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[test]
fn publication_sync_failure_keeps_intent_and_cleanup_waits_for_commit() {
    let workspace = Workspace::new();
    runtime().block_on(async {
        let mut fixture = Fixture::new(false);
        fixture.failure = Some(Phase::PublicationSync);
        let manager = open(&workspace, fixture).await;
        let id = add(&manager, &workspace).await;
        manager.start(id).await.unwrap();
        wait_sync_pending(&manager, id).await;
        assert!(matches!(
            manager.cancel(id).await,
            Err(ManagerError::TooLate)
        ));
        let output = destination(&workspace);
        let inode = fs::metadata(&output).unwrap().ino();
        assert_eq!(fs::read(&output).unwrap(), payload());
        assert_eq!(entries(&root(&workspace)).len(), 2);
        manager.shutdown().await.unwrap();

        let mut fixture = Fixture::new(false);
        fixture.failure = Some(Phase::PublicationSync);
        let manager = open(&workspace, fixture).await;
        wait_sync_pending(&manager, id).await;
        assert_eq!(entries(&root(&workspace)).len(), 2);
        manager.shutdown().await.unwrap();

        let manager = open_script(&workspace, Script::new(vec![]), 0).await;
        let snapshot = manager.snapshot(id).await.unwrap();
        assert_eq!(snapshot.state, DownloadState::Completed);
        assert!(snapshot.publication_warning.is_none());
        assert_eq!(fs::metadata(&output).unwrap().ino(), inode);
        assert_eq!(fs::read(&output).unwrap(), payload());
        assert!(entries(&root(&workspace)).is_empty());
        manager.shutdown().await.unwrap();
    });
}

#[test]
fn sqlite_commit_failure_rolls_back_intent_or_completed() {
    for (phase, reject_state) in [
        (Phase::BeforeGrant, "finalizing"),
        (Phase::AfterGrant, "completed"),
    ] {
        let workspace = Workspace::new();
        runtime().block_on(async {
            let (fixture, signal, release) = Fixture::gated(false, phase);
            let manager = open(&workspace, fixture).await;
            let id = add(&manager, &workspace).await;
            manager.start(id).await.unwrap();
            reached(signal).await;
            let db = database(&workspace);
            db.execute_batch(&format!(
                "CREATE TABLE injected(missing INTEGER REFERENCES downloads(id) DEFERRABLE INITIALLY DEFERRED);
                 CREATE TRIGGER fail_commit AFTER UPDATE OF state ON downloads WHEN NEW.state='{reject_state}'
                 BEGIN INSERT INTO injected VALUES (-1); END;"
            )).unwrap();
            release.send(()).unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let snapshot = manager.snapshot(id).await;
                    if matches!(snapshot, Err(ManagerError::Database | ManagerError::Closed)) {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            }).await.unwrap();
            let target = destination(&workspace);
            if reject_state == "finalizing" {
                assert_eq!(publish_state(&workspace), ("verifying".into(), 0, 1));
                assert!(!target.exists());
            } else {
                assert_eq!(publish_state(&workspace), ("finalizing".into(), 1, 1));
                assert_eq!(fs::read(&target).unwrap(), payload());
                assert_eq!(fs::metadata(&target).unwrap().nlink(), 2);
            }
            assert!(partial(&workspace).exists());
            db.execute_batch("DROP TRIGGER fail_commit; DROP TABLE injected;").unwrap();
            drop(db);

            let manager = open_script(&workspace, Script::new(vec![]), 0).await;
            if reject_state == "finalizing" {
                let paused = manager.snapshot(id).await.unwrap();
                assert_eq!(paused.state, DownloadState::Paused);
                assert_eq!(paused.durable_bytes, payload().len() as u64);
                manager.resume(id).await.unwrap();
            }
            state(&manager, id, DownloadState::Completed).await;
            assert_eq!(fs::read(&target).unwrap(), payload());
            manager.shutdown().await.unwrap();
        });
    }
}

fn fallback(ignored: bool) -> Step {
    if ignored {
        step(Some(4), "200 OK", "Content-Length: 8\r\n", b"ignored!")
    } else {
        step(
            Some(4),
            "206 Partial Content",
            "ETag: \"v2\"\r\nContent-Range: bytes 4-7/8\r\nContent-Length: 4\r\n",
            b"tail",
        )
    }
}

const FRESH_TEST: &str =
    "manager::tests::publication_tests::fresh_generation_survives_process_kill";

#[test]
fn fresh_generation_survives_process_kill() {
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        let label = std::env::var(CHILD_PHASE).unwrap();
        let (scenario, barrier) = label.split_once(':').unwrap();
        let phase = match barrier {
            "before-commit" => Phase::BeforeFresh,
            "after-commit" => Phase::FreshCommitted,
            "after-unlink" => Phase::FreshUnlinked,
            "after-reclaim" => Phase::FreshReclaimed,
            _ => unreachable!(),
        };
        let mut step = fallback(scenario == "ignored");
        let (gated, signal, _keep_blocked) = Fixture::gated(false, phase);
        step.fixture.gate = gated.gate;
        runtime().block_on(async move {
            let manager = DownloadManager::open_with(
                PathBuf::from(root).join("output"),
                Default::default(),
                worker::Source::Script(Script::new(vec![step])),
            )
            .await
            .unwrap();
            manager.resume(job_id()).await.unwrap();
            reached(signal).await;
            println!("{CHILD_READY}");
            std::io::stdout().flush().unwrap();
            std::future::pending::<()>().await;
        });
        return;
    }
    for scenario in ["ignored", "changed"] {
        for phase in [
            "before-commit",
            "after-commit",
            "after-unlink",
            "after-reclaim",
        ] {
            let workspace = Workspace::new();
            let (id, old) = seed_partial(&workspace, false, Some("\"v1\""));
            kill_at(
                FRESH_TEST,
                &root(&workspace),
                &format!("{scenario}:{phase}"),
            );
            let after_commit = phase != "before-commit";
            let old_exists = matches!(phase, "before-commit" | "after-commit");
            assert_eq!(old.exists(), old_exists);
            if old_exists {
                assert_eq!(fs::read(&old).unwrap(), b"four");
            }
            let current = Store::open(&workspace.output()).unwrap().get(id).unwrap();
            let expected = if after_commit { 0 } else { 4 };
            assert_eq!(current.snapshot.durable_bytes, expected);
            if after_commit {
                assert!(current.stage.is_none());
                assert!(current.etag.is_none());
                assert!(current.effective_url.is_none());
                assert!(current.prefix.is_none());
                assert!(!current.complete);
            }
            if phase == "after-commit" || phase == "after-unlink" {
                assert!(current.retired_generation.is_some());
            }
            // An unrelated replacement at the retired stage path must survive.
            let replacement = scenario == "changed" && phase == "after-commit";
            if replacement {
                fs::rename(&old, old.with_extension("external-stage")).unwrap();
                fs::write(&old, b"externally supplied").unwrap();
            }
            runtime().block_on(async {
                let mut script = Vec::new();
                if !after_commit {
                    script.push(fallback(scenario == "ignored"));
                }
                script.push(step(
                    None,
                    "200 OK",
                    "ETag: \"v2\"\r\nContent-Length: 8\r\n",
                    b"new data",
                ));
                let script = Script::new(script);
                let manager = open_script(&workspace, script.clone(), 0).await;
                let paused = manager.snapshot(id).await.unwrap();
                assert_eq!(paused.state, DownloadState::Paused, "{scenario} {phase}");
                assert_eq!(paused.durable_bytes, expected);
                if after_commit && !replacement {
                    assert!(!old.exists());
                }
                manager.resume(id).await.unwrap();
                let completed = state(&manager, id, DownloadState::Completed).await;
                assert_eq!(completed.initial_durable_bytes, 0);
                assert_eq!(completed.newly_received_bytes, 8);
                assert_eq!(fs::read(completed.destination).unwrap(), b"new data");
                let expected_requests = if after_commit {
                    vec![None]
                } else {
                    vec![Some(4), None]
                };
                assert_eq!(*script.seen.lock().unwrap(), expected_requests);
                if replacement {
                    assert_eq!(fs::read(&old).unwrap(), b"externally supplied");
                    assert_eq!(
                        fs::read(old.with_extension("external-stage")).unwrap(),
                        b"four"
                    );
                }
                manager.shutdown().await.unwrap();
            });
        }
    }
}

#[test]
fn retry_after_over_the_cap_pauses_across_restart_and_a_lower_cap_cannot_shorten_it() {
    for (original_max, hint, destination_state) in [
        (1, "120", DownloadState::Paused),
        (120, "120", DownloadState::Retrying),
        (1, "999999999999999999999999999", DownloadState::Paused),
    ] {
        let workspace = Workspace::new();
        let script = Script::new(vec![step(
            None,
            "429 Too Many Requests",
            &format!("Retry-After: {hint}\r\nContent-Length: 0\r\n"),
            b"",
        )]);
        runtime().block_on(async {
            let mut config = ManagerConfig::default();
            config.retry.max_delay = Duration::from_secs(original_max);
            let manager = DownloadManager::open_with(
                workspace.output(),
                config.clone(),
                worker::Source::Script(script.clone()),
            )
            .await
            .unwrap();
            let id = add(&manager, &workspace).await;
            manager.start(id).await.unwrap();
            let scheduled = state(&manager, id, destination_state).await;
            let deadline = scheduled.retry_at_ms.unwrap();
            assert!(deadline >= scheduled.updated_at_ms + 119_000);
            assert_eq!(scheduled.retry_count, 1);
            if destination_state == DownloadState::Paused {
                assert!(matches!(
                    manager.resume(id).await,
                    Err(ManagerError::RetryDeferred)
                ));
            }
            manager.shutdown().await.unwrap();

            config.retry.max_delay = Duration::from_secs(1);
            let reopened = DownloadManager::open_with(
                workspace.output(),
                config,
                worker::Source::Script(script.clone()),
            )
            .await
            .unwrap();
            assert!(matches!(
                reopened.resume(id).await,
                Err(ManagerError::RetryDeferred)
            ));
            let deferred = reopened.snapshot(id).await.unwrap();
            assert_eq!(deferred.state, DownloadState::Paused);
            assert_eq!(deferred.retry_at_ms, Some(deadline));
            assert_eq!(deferred.retry_count, 1);
            assert_eq!(*script.seen.lock().unwrap(), [None]);
            assert_eq!(
                reopened.cancel(id).await.unwrap().state,
                DownloadState::Cancelled
            );
            reopened.shutdown().await.unwrap();
        });
    }
}

#[test]
fn competing_start_commands_cannot_both_acquire_the_destination() {
    let workspace = Workspace::new();
    runtime().block_on(async {
        let (fixture, signal, release) = Fixture::gated(true, Phase::Wrote);
        let manager = open(&workspace, fixture).await;
        let first = add(&manager, &workspace).await;
        let alias = root(&workspace).join("alias");
        fs::create_dir(&alias).unwrap();
        let second = manager
            .add(
                "http://example.invalid/competing",
                alias.join("../download.bin"),
            )
            .await
            .unwrap();
        let contenders = [first, second].map(|id| {
            let manager = manager.clone();
            tokio::spawn(async move { (id, manager.start(id).await) })
        });
        let [a, b] = contenders;
        let (winner, loser) = match (a.await.unwrap(), b.await.unwrap()) {
            ((winner, Ok(_)), (loser, Err(ManagerError::DestinationClaimed)))
            | ((loser, Err(ManagerError::DestinationClaimed)), (winner, Ok(_))) => (winner, loser),
            _ => panic!("expected exactly one claim"),
        };
        reached(signal).await;
        assert_eq!(
            manager.snapshot(loser).await.unwrap().state,
            DownloadState::Queued
        );
        assert_eq!(publish_state(&workspace).2, 1);
        release.send(()).unwrap();
        manager.cancel(winner).await.unwrap();
        manager.shutdown().await.unwrap();
    });
}

#[test]
fn disappearing_output_during_cleanup_preserves_the_private_anchor() {
    let workspace = Workspace::new();
    runtime().block_on(async {
        let (fixture, signal, release) = Fixture::gated(false, Phase::RecoveryCleanedStage);
        let manager = open(&workspace, fixture).await;
        let id = add(&manager, &workspace).await;
        manager.start(id).await.unwrap();
        reached(signal).await;
        let output = destination(&workspace);
        assert_eq!(fs::read(&output).unwrap(), payload());
        assert_eq!(publish_state(&workspace), ("completed".into(), 1, 1));
        fs::remove_file(&output).unwrap();
        release.send(()).unwrap();
        let snapshot = manager.snapshot(id).await.unwrap();
        assert_eq!(snapshot.state, DownloadState::Completed);
        assert_eq!(
            snapshot.publication_warning.as_deref(),
            Some("publication_cleanup_uncertain")
        );
        let private_entries = entries(&root(&workspace));
        assert_eq!(private_entries.len(), 1);
        assert_eq!(fs::read(&private_entries[0]).unwrap(), payload());
        assert!(!output.exists());
        manager.shutdown().await.unwrap();
    });
}
