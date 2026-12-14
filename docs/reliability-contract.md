# Reliability contract

These requirements govern the engine across Phase 1. The standalone API
uses anonymous staging. The managed queue uses persistent checkpoints, safe
HTTP resume and startup reconciliation of publication intents.

## Completion evidence

| Evidence | What the engine may report |
| --- | --- |
| Transport completion | The HTTP response ended with valid framing. Where a length was supplied, the checked actual body length matches. A correctly terminated chunked message can finish with total length unknown. A bare close on a close-delimited response is ambiguous and requires an independently trusted expected length or digest. |
| Local readback | Re-reading the owned staged file yields the recorded length and SHA-256 of the validated transfer. This detects discrepancies between received and staged bytes. Equal length alone is weaker. |
| Trusted digest verification | The SHA-256 of the actual file matches an expected SHA-256 obtained from an independently trusted source. A locally computed hash, strong ETag or successful TLS connection alone cannot establish this. |

Track received, written and durable bytes separately. A full progress bar is
insufficient for completion. Publish the terminal state only after verification,
safe publication and the completion transaction.

## HTTP requirements

- Use verified HTTPS for HTTPS URLs. Validate certificates and hostnames.
  Limit redirects, reject HTTPS downgrade, strip credentials across origins
  and re-evaluate the effective resource before sending resume headers.
- Request identity encoding and disable automatic decoding. Reject unexpected
  content encoding. Pin representation-selecting request context for resume.
  Treat HEAD and Accept-Ranges as hints. Start a fresh 200 in a new generation.
- Resume only from a verified local checkpoint for the same effective resource
  with a strong ETag. Send Range and If-Range. Weak ETags and Last-Modified
  alone do not authorize resume. The effective resource and the direct HTTP/1
  identity request context are persisted. Range requests target the saved
  effective URL and do not follow redirects. A redirect or 200 response discards
  that response and can start a clean generation from the original URL.
- Require a matching strong ETag and a single 206 range with exact next
  offset, consistent bounds and total, and matching actual body length. The
  response Content-Length, when present, describes that response body.
  Reject overlaps, gaps, multipart or unsolicited partial responses. Accept
  shorter sequential ranges after clean EOF and commit their validated prefix
  before requesting more. A 416 can trigger the single safe fallback. A
  matching local size cannot authorize completion. A previously recorded
  transport EOF can go directly to readback after revalidating the stage.
- Detect invalid framing, early EOF, stalls, missing chunk termination and
  inconsistent lengths. Use checked arithmetic on all sizes, offsets, range
  endpoints and counters. Reject values beyond file, DB or configured limits.
- Use bounded, interruptible retries for transient network failures and
  selected HTTP errors. A changed representation requires fresh staging.
  Surface certificate, integrity, protocol, space and access errors distinctly.

New jobs default to three automatic retries. The budget is stored per job and
a reopened manager can apply a lower limit to future scheduling. Retryable
HTTP responses are 408, 429, 500, 502, 503 and 504. Confirmed transient I/O
includes connection interruption, truncated bodies and connection, header
or body deadlines. Unknown connector failures, invalid TLS, malformed
framing, integrity failures and storage failures are not automatically retried.
Backoff defaults to one second with exponential growth, up to 25% positive
jitter and a 30-second local cap. A valid decimal or HTTP-date Retry-After
is a lower bound. If it exceeds the automatic window, the attempt consumes
its retry allowance, persists the full deadline and becomes Paused. Resume
can schedule the remaining delay when it fits the window or start after it
elapses. A pending deadline from an older schema may have been shortened
by the prior engine. Such jobs remain paused with `retry_deadline_unknown`
and can be cancelled. Current-process waits include a monotonic bound.
Persisted deadlines after restart rely on the system clock.

Representation fallback is limited to one fresh generation per job. A
transaction switches to an empty attempt and marks the previous attempt
retired before touching its file. If interrupted after that commit, the new
generation recovers paused with zero progress. Cleanup checks the retired
identity and prefix before deleting any owned file or releasing its
reservation. Changed or replaced material is retained.

Protocol references: [HTTP semantics](https://www.rfc-editor.org/rfc/rfc9110.html)
and [HTTP/1.1 framing](https://www.rfc-editor.org/rfc/rfc9112.html).

P1.3 accepts Hyper's transfer-encoding precedence in direct, non-pooled
HTTP/1.1. Reqwest retains the normalized chunked header and hides the
overridden wire Content-Length. Chunked completion requires a clean decoder
end, including the terminating chunk and trailer section. Close-delimited
bodies still require independent evidence. Publication also requires staged
readback and a matching trusted digest when supplied. See
[implementation decisions](decisions.md#p13-implementation-decisions).

Connection, headers and waiting for body data have separate deadlines.
Disk writes and inline callbacks are outside the body deadline. The public
`written` count includes only completed writes. A failing write may have
changed part of the anonymous stage before reporting an error. The incomplete
stage is discarded and there is no progress callback for that partial write.

## Persistence and storage

The P1.4 adapter creates owner-only stage files with exclusive open in a
private `.download-manager-staging` directory on the destination APFS volume.
The store and staging checks reject symlinks, extended ACLs and group/other
access. Queue rows contain source and effective URLs. Treat the private local
database and any backups as sensitive. Application-level encryption is outside
P1.4.

At each checkpoint the worker finishes its writes, synchronizes the stage
and staging directory, then sends the durable offset and a digest cloned
from its incremental SHA-256 state. The coordinator commits both together.
The default thresholds are 4 MiB or two seconds of dirty data, including
while waiting for network bytes. Pausing or shutting down an active download
forces a checkpoint before the worker settles. The manager reserves space
conservatively, including for retained partials, and surfaces short writes,
disk-full errors and database failures.

After an interruption the engine reopens the recorded file without following
links and checks device and inode, committed length and prefix hash. It
truncates an uncommitted tail only after these checks pass. Short, missing or
changed prefixes produce a failed outcome and preserve unknown material.
The cleanup guard applies inside the private namespace. The store and stage
directories must remain under the user's control. This is not isolation from
a malicious process running as that same user.

**Metadata policy.** Use rusqlite with bundled SQLite.
Protect the DB directory and restrict its DB, journal/WAL, sidecars and backups
to the user. Minimize retained private metadata. Keep authorization secrets
out of logs and prefer OS-managed secret storage if persistence is necessary.
Treat signed URLs as credentials. A URL requiring renewed authorization may
need user input after restart. Proposed file modes on macOS are 0700 for the
app-owned data directory and 0600 for metadata and staging files.

**Schema.** `downloads` records job state, destination and retry policy.
`download_attempts` records representation identity, stage identity,
durable offset, prefix and verified digests, and framing evidence.
`publication_intents` binds the prepared clone, parent, cleanup status
and any warning to the exact attempt. `destination_claims` uniquely reserves
the directory identity and filename bytes within the queue. APFS itself
arbitrates aliases and writers outside the queue. Numbered migrations are
transactional with `user_version` and refuse newer schemas. Unknown lengths
are nullable and byte counts fit SQLite's signed integer range.

**Checkpoint protocol**

1. Check configured per-file and aggregate staging limits, including unknown
   lengths and old generations awaiting cleanup. Reserve space in the engine's
   accounting before writes. Free-space readings are advisory. Handle ENOSPC
   or quota errors at create, short write, flush, DB commit and publication.
2. Create a private, exclusive stage on the destination filesystem with a
   random name recorded against the generation. Record its identity and hold the parent
   directory and file handles. Reject symlinks and unexpected file types.
3. Update the running SHA-256 as contiguous bytes are successfully written.
   Finalize a clone of the running hash for checkpoints. Start by measuring a
   checkpoint every 4 MiB or two seconds of progress, plus pause, shutdown
   and valid EOF. Avoid whole-prefix rescans during normal transfers.
4. Sync file contents and required directory entries before committing the
   offset, prefix digest and framing evidence. On DB failure retain the older
   checkpoint. On restart rehash the committed prefix once to validate and
   rebuild the running hash. Truncate an uncommitted tail only on an identified,
   owned file with a matching prefix. Preserve replaced or ambiguous files.
5. If a file is missing, short or changed at the same length, invalidate the
   checkpoint and surface recovery or restart in a fresh generation. Restore
   interrupted transfers as paused. Stale metadata must never authorize append.

## Publication and crash windows

P1.3 binds an open directory before networking and publishes with a
descriptor-based, no-follow, no-replace clone. It checks the directory identity
again before reporting the current absolute path. The path describes the
verified namespace at that instant. Later renames and replacements can change
any path's meaning. An unverifiable path after a successful clone produces
a distinct error and leaves the output in place.

Dropping the standalone future can leave blocking finalization running.
For managed downloads, the coordinator serializes cancellation with committing
`Finalizing`. Cancellation accepted before the intent prevents publication.
After the commit, cancellation returns `TooLate`.

The managed writer settles its writes and syncs the stage. A clean transport
EOF, exact staged length, full readback SHA-256 and any trusted digest must
check out. It clones the verified descriptor into the private directory,
checks the distinct clone's identity and contents, and creates a second
private hard link to the clone. The coordinator then commits the verified
digest and publication intent in one SQLite transaction.

The worker uses descriptor-relative `renameatx_np` with `RENAME_EXCL` and
`RENAME_NOFOLLOW_ANY` to move the second link into the held destination
directory. The private anchor survives the rename. Recovery requires the
same file identity and creation time at the anchor and output, exact length
and SHA-256. The consumed private name is evidence that the rename ran.
A missing output after that point is uncertain and is never republished
automatically. On the live path, a renamed directory can return a verified
new absolute pathname. A pathname describes the namespace at the time it
was verified. [Darwin rename](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/man/man2/rename.2)

| Observed at startup | Reconciliation |
| --- | --- |
| No committed intent | Restore a validated checkpoint as Paused. An unregistered private clone left by interruption during preparation is preserved outside reservation accounting. It cannot publish. |
| Intent with both private links | Validate the original stage and the clone before attempting the exclusive rename. Preserve existing targets, including symlinks. |
| Intent with a consumed rename source | Verify the surviving anchor against the output and recheck contents. A missing, replaced or changed output produces `publication_uncertain` without a second rename. |
| Completed with cleanup pending | Keep the recorded completion. Revalidate the output and independently verify the stage before cleanup. Preserve candidates and record `publication_cleanup_uncertain` if the evidence no longer checks out. |
| Directory unavailable or replaced | Recovery requires the same directory at its recorded location and leaves candidates for inspection when it cannot reopen that directory. A completed job's path remains historical if cleanup cannot revalidate it. |
| Older Finalizing row without an intent | Report `publication_uncertain` and preserve candidates. Older Completed rows keep their recorded history. |

After verification, synchronize the clone and both affected directories.
A sync failure keeps the intent and records `publication_sync_pending` for
startup to retry. After SQLite commits Completed, cleanup removes the
ownership-checked stage first and the private anchor last, then releases the
reservation and claim. Live cleanup checks the identities and metadata of
the versions read back by the worker. Startup rehashes files needed for
recovery. An interruption while cleaning up can safely repeat
the checks on the next open. The engine does not monitor completed outputs
after their cleanup is recorded.

SQLite uses WAL, `synchronous=FULL` and macOS `fullfsync=ON` for WAL and
checkpoint sync requests. The bundled VFS can fall back to `fsync` if the
stronger operation fails. The adapter requests regular-file `fsync` and
`F_FULLFSYNC` for publication. It accepts an unsupported full-sync operation
after successful `fsync` and treats other errors as failures. Directory syncs
use `fsync`. Process termination and injected failures qualify recovery on
the test host. Power-loss durability and execution on macOS 15 require
separate qualification. [SQLite durability settings](https://www.sqlite.org/pragma.html#pragma_fullfsync)
[Darwin fcntl](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/man/man2/fcntl.2)

## Native clients

The C ABI and Swift wrapper use the same coordinator and persistent state.
Their commands cannot bypass the writer generation, destination claim,
verified publication or cancellation boundary. The ABI returns TooLate
after the durable publication intent. Progress polling can miss transient
states. Read terminal snapshots for the settled result. Optional counters,
speed and ETA follow the Rust snapshot evidence. Shutdown waits for
checkpointing, publication and release of the queue lock. Releasing the
native handle alone only invalidates the token and allows outstanding calls
to finish. See the [ABI contract](ffi.md) for buffer ownership and
process-failure limits.

## macOS application

Relay uses Rust's lifecycle states and the last returned snapshot to present
progress and available commands. A full progress bar can accompany
Verifying or Finalizing. Rust decides command outcomes and the app displays
TooLate explicitly when cancellation loses the publication race.

The destination preflight is advisory. The engine still binds the parent
and publishes without replacement, including after destination races.
Normal quit stops polling, rejects new commands and waits for Rust
settlement before releasing the manager. A restored paused job stays
paused pending user action. The local development build uses macOS
filesystem permissions. See the [access contract](../apps/macos/README.md#app-support-and-destination-access).
