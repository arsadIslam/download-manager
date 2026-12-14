# Architecture

## Approved boundaries

The Cargo workspace has a portable Rust library and a native boundary crate.
The first client is SwiftUI on Apple Silicon, targeting macOS 15 subject to
qualification. Local APFS is the first supported destination filesystem.
Rust owns the queue, single-connection HTTP/HTTPS transfers, persistence,
recovery, file verification and the decision to publish. The app owns
presentation, native directory access and lifecycle. See the
[decision record](decisions.md) for scope and deferred work.

## Proposed organization

Start with modules in the core crate as their milestones arrive:

P1.3 implements `download` for orchestration, limits and progress, `http` for
Reqwest and response policy, `storage` for blocking staging, hashing, readback
and publication, and `error` for typed failures. Each transfer awaits one
chunk write before advancing the body stream. Incremental hashing and
readback use bounded buffers. The CLI is a downstream API consumer.

| Responsibility | Owner and boundary |
| --- | --- |
| Queue and commands | A coordinator accepts add, pause, resume, cancel, retry and shutdown. It serializes transitions, grants one writer per job, and rejects stale messages by generation. |
| HTTP and transfer | One Tokio runtime per engine. Async Reqwest receives one response body at a time per job. The HTTP policy checks representation identity and framing before the writer can consume bytes. |
| File and limits | A per-job writer owns its descriptor, validates checked offsets and quotas, checkpoints its running hash and performs staged-file readback. Keep blocking file work off network threads. |
| Metadata and recovery | A dedicated blocking store worker owns the SQLite writer. The coordinator publishes durable job snapshots only after the transaction succeeds. An exclusive engine-directory lock also serializes recovery across processes. |
| Progress and errors | Expose received, written and durable offsets, optional total, speed from a monotonic clock, optional ETA, and typed failures. Omit speed/ETA when evidence is inadequate. Redact private request and filesystem data from diagnostics. |
| Platform access | macOS selects and authorizes a directory and, when sandboxed, maintains security-scoped access through publication. Keep OS-specific access and safe publication operations narrow. Add other adapters when their requirements are known. |

## Proposed lifecycle

| State | Permitted outcomes |
| --- | --- |
| Queued | Connecting, Paused or Cancelled |
| Connecting | Downloading after header validation, Retrying, Pausing, Failed or Cancelled |
| Downloading | Pausing, Retrying, Verifying after end-of-message evidence, Failed or Cancelled |
| Pausing | Paused after stopping the writer and committing its checkpoint, Failed, or Cancelled |
| Paused | Connecting on explicit resume, Retrying if a saved backoff still applies, or Cancelled |
| Retrying | Connecting after bounded backoff, Paused, Failed or Cancelled |
| Verifying | Finalizing after checks pass, Failed, or Cancelled before publication intent |
| Finalizing | Completed after verified publication and commit, Failed on conflict or unprovable ownership, or Finalizing with a sync warning pending reopen |
| Startup reconciliation | Interrupted transfers with valid checkpoints become Paused. Committed publication intents reconcile automatically when the evidence permits. Preserve queued and paused user intent. |
| Failed | Queued on explicit retry after reconciling retained data, or Cancelled |
| Completed, Cancelled | Terminal. Clearing history and deleting user files are separate actions. |

The coordinator orders competing commands. Acknowledgement means accepted.
Drain the old writer before a new generation can write. Cancellation accepted
before publication intent prevents publication. After intent commits, report
that cancellation was too late and let finalization or recovery finish.

## P1.4 managed queue

A dedicated coordinator thread owns the SQLite connection. The store opens a
private local database directory under an exclusive OS lock and enables
foreign keys, WAL and `synchronous=FULL`. The first migration defines stable
identities in `downloads` and generation-keyed metadata in
`download_attempts`. Migration and the `user_version` update share one
transaction. A newer schema is rejected before changing its journal settings.

The coordinator is the only authority that hands out a writer, advances state
or grants publication. Starting a queued job commits its new generation and
space reservation before launching the worker. Each worker has a dedicated
thread and drives a single-thread Tokio runtime only around network futures.
File operations run outside those futures. Control events carry the download
ID and generation. The coordinator rejects stale events and acknowledges
checkpoints and publication grants only after SQLite commits. It joins each
writer before committing a stop or terminal outcome. SQL constraints reinforce
the transition rules and checkpoint ordering.

`DownloadManager` is a cloneable async command handle. `start` returns the
persisted Connecting snapshot. `pause` and `cancel` wait for a settled
snapshot. Repeated requests coalesce, and cancellation takes priority over
a pending pause. A cancellation after the Finalizing commit returns
`TooLate`. Dropped command futures leave queued commands under manager
ownership. Await `shutdown` to pause active transfers, allow granted
publication to settle and release the database lock. Dropping the final
handle requests shutdown without waiting for it.

The start command applies to queued jobs only. Restart validates identity,
durable length and digest before truncating an uncommitted tail. If validation
fails, the engine reports failure and preserves candidate files. Recovery of
Finalizing and Completed is handled by the publication protocol below.

## P1.5 resume and retry

The coordinator offers `resume` for Paused jobs. A new generation inherits
only the recorded durable prefix, validators and matching request context.
The worker revalidates the file and reconstructs its SHA-256 state before
issuing a range. A fresh fallback first commits a new attempt that references
no old stage. It then releases the old reservation only after safe cleanup
and allocates space before launching a fresh writer. The job records the
retired generation as part of the switch. Startup can finish the retired
cleanup independently of the now-empty current attempt.

Transient failure checkpoints the prefix before the worker exits. After
joining the worker, the coordinator records the consumed allowance and
uncapped earliest retry time in SQLite. Retrying has a timer and no writer.
Pause, shutdown and reopen preserve backoff. A server delay beyond the
automatic window leaves the job paused. Explicit resume honors the full
remaining deadline, including after a change to the local retry cap.

Snapshots report the durable offset inherited by the current generation,
newly received bytes, total written and durable bytes, and the retry count.
Throughput counts only new writes. ETA uses the remaining representation
length and stays unset when no usable speed or total is known.

## P1.6 managed publication

The coordinator acquires a destination claim when it starts a managed job and
keeps the claim across generations and pause. The macOS storage adapter
prepares a private APFS clone of the verified stage and a second link to the
clone. It syncs these entries before the coordinator grants publication.
The intent transaction binds the clone's identity, creation time and
directory to the verified attempt and its clean EOF and hash. A separate
atomic exclusive rename moves one of the links into the destination. The
original clone name provides proof across process interruption, and the
disappearance of the second private name distinguishes a completed rename
from an unperformed one.

The worker verifies the destination against the anchor and synchronizes the
file and directory changes. The coordinator joins the worker and commits
Completed only after checking the published file's current identity and
path. It then reconciles cleanup. Storage errors and uncertainty retain
evidence and surface a state or warning. See the
[reliability contract](reliability-contract.md#publication-and-crash-windows)
for crash windows and limits.

## P1.7 native boundary

The versioned C static library wraps the existing Rust manager with opaque,
generation-checked handles. Registry lookups retain the manager across a call
and release invalidates the token immediately. C commands block on one shared
Tokio handle and the core keeps its existing coordinator and worker threads.
C-owned buffers return typed snapshots and a separate path byte arena.
Every exported entry point contains unwinding Rust panics.

The Swift integration submits blocking calls to a per-manager serial dispatch
queue. It exposes async commands, typed snapshots and a stream polled at
approximately 5 Hz during active work. The Rust snapshot owns lifecycle truth.
Shutdown waits for the queue and workers to settle, and release clears the
handle. Review the [native ABI contract](ffi.md) for ownership, linking and
security-scoped directory access.

## P1.8 native app

Relay Downloads uses a SwiftUI sidebar, table and selection details with a
MainActor presentation model. The model maps Rust snapshots to labels and
advisory action availability. It reserves one command slot. A command waits
for the current list poll to settle before dispatching. The active poll waits
200 ms between reads and stops when the latest snapshots show no active work.
An idle command refreshes once.

The add sheet validates inputs and preflights the destination off the main
actor. Integrity expectations use the additive V1.1 ABI and persist per job.
The earlier add operation retains the manager defaults. Preference storage,
destination access and AppKit termination are separate from the SwiftUI views.
The delegate defers quit while the model stops polling, rejects new commands
and awaits Rust settlement and release. See the [macOS guide](../apps/macos/README.md).
