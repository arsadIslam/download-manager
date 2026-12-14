# Architecture decisions

| Status | Decision and consequence |
| --- | --- |
| Approved | Independent Git repository and Cargo workspace. Product tests and builds must work in a standalone checkout. Research remains separate. |
| Approved | Rust owns portable transfer logic. A separate C-compatible crate connects native clients. SwiftUI owns macOS presentation and platform access. |
| Approved | Start with local development distribution, Apple Silicon, macOS 15 subject to verification, and local APFS. Poll progress at approximately 5 Hz while active. |
| Approved | Use Tokio, Reqwest with rustls, and later rusqlite with bundled SQLite. Keep SQLite and header generation out of the initial headless graph. |
| Approved | Single connection per job, strong-ETag-only resume, interrupted transfers restored as paused, committed publication intents reconciled automatically. |
| Approved | Accept correctly framed unknown-length bodies. Ambiguous close-delimited bodies require a trusted expected length or digest. |
| Deferred | Windows, Android, browser integration, video downloads, multi-connection transfers and dynamic segmentation. |
| Proposed | One coordinator, a blocking store worker, snapshot-based FFI, the schema, checkpoint thresholds, retry budgets and publication adapter in the design docs. Qualify these at their respective milestones. |

## Initial dependency selection

Exact direct versions, Cargo.lock and the Rust 1.100.1 pin identify the qualified build.
All direct default feature sets are disabled. Features listed are the ones
requested directly; Cargo also unifies features requested by transitives.

| Dependency | Version / features | Published Rust floor | Purpose / license |
| --- | --- | --- | --- |
| [Tokio](https://github.com/tokio-rs/tokio/blob/tokio-1.54.1/tokio/Cargo.toml) | 1.54.1, rt, sync, time | 1.85 | Runtime, channels and timers. Reqwest pulls its socket integration. MIT. |
| [Reqwest](https://github.com/seanmonstar/reqwest/blob/v0.13.5/Cargo.toml) | 0.13.5, rustls | 1.85 | Async client with incremental response reads. Omit optional HTTP/2, compression, cookies, multipart and stream adapters. MIT or Apache-2.0. |
| [thiserror](https://github.com/dtolnay/thiserror/blob/2.0.21/Cargo.toml) | 2.0.21, std | 1.77 | Typed internal errors. MIT or Apache-2.0. |
| [tracing](https://docs.rs/crate/tracing/0.1.44/source/Cargo.toml) | 0.1.44, std | 1.65 | Structured diagnostics without attribute macros or a subscriber dependency. MIT. |
| [sha2](https://github.com/RustCrypto/hashes/blob/sha2-v0.11.3/sha2/Cargo.toml) | 0.11.3, no optional features | 1.88 | Incremental SHA-256 and readback. MIT or Apache-2.0. |

The workspace declares Rust 1.88 as the direct-dependency floor. It is a
candidate MSRV until a locked build is tested on that compiler. Stable is the
intended development compiler. The final resolved graph may raise the floor.

Reqwest's [rustls feature](https://docs.rs/crate/reqwest/latest/features)
selects rustls, aws-lc-rs and platform certificate verification. Keep a single
provider for rustls. There is no direct rustls, native-tls or OpenSSL selection.
The [provider's Apple build matrix](https://aws.github.io/aws-lc-rs/requirements/apple.html)
lists a C/C++ compiler for non-FIPS arm64 builds. CMake and Go are listed for
FIPS. The deployment target applies to Rust and native compilation. Inspect
the linked Mach-O minimum OS and test on macOS 15 before claiming compatibility.

When Cargo is available, inspect the actual Apple graph with
`cargo tree --locked --target aarch64-apple-darwin -e features` and
`cargo tree --locked --target aarch64-apple-darwin -d`. Trace features into
rustls and rustls-webpki, identify any ring, second rustls version or native TLS
backend, and establish which provider the client actually installs. Inspect
`cargo metadata --locked --format-version 1` for package versions, MSRVs and
license expressions. Review native crypto licenses and notices as well as Rust
crate metadata before distribution. Direct licenses above do not cover every
transitive component.

## Qualification status and deviations

The P1.2 lock contained 160 external packages plus two workspace members.
The Apple target feature tree uses rustls 0.23.48, aws-lc-rs 1.19.0,
aws-lc-sys 0.47.0 and rustls-platform-verifier 0.7.1. The native target
tree showed no duplicates or active ring/native-tls/OpenSSL backend. A
lockfile entry for ring does not select it for this build.

The highest declared Rust requirement in filtered dependency metadata was
1.88 (including sha2 and ICU crates). Actual builds qualified 1.100.1.
Preserve upstream notices including Unicode-3.0 for ICU, ISC, BSD, and the
compound native AWS-LC license expression. Review bundled native notices
and the exact shipping target before distribution.

## P1.3 implementation decisions

- Keep Reqwest in direct, non-pooled HTTP/1 mode. Hyper 1.13.1 removes wire
  `Content-Length` whenever `Transfer-Encoding` is present. In this approved
  configuration the normalized `Transfer-Encoding: chunked` and a clean
  decoder end are sufficient transport evidence. A response with neither
  framing header still requires an independent length or digest. Reject
  unsupported transfer codings and enforce supplied expectations. Reqwest
  cannot expose the discarded wire length.
- Use Darwin's `tmpfile` for an exclusively created anonymous stage, and
  publish by open descriptor with `fclonefileat` on local APFS. The staged
  descriptor remains open from creation through verification and clone,
  eliminating source pathname substitution. The destination directory is
  opened before network I/O and its descriptor defines the location through
  publication. Use `CLONE_NOFOLLOW_ANY` and the kernel's atomic no-replace
  operation. Resolve the current directory pathname from the descriptor
  before and after the clone and verify the device and inode against the
  open directory. A renamed directory can yield a new absolute result path.
  A removed directory fails. If the clone succeeded but the path cannot be
  verified, report `PublishedPathUnavailable` and preserve the result.
  The checked path is a snapshot and may change after verification.
  Require matching device IDs for stage and destination. Keep named,
  recoverable staging and managed cancellation for P1.4.
- Add direct macOS `libc` 0.2.191 (for Darwin calls). Reuse already locked
  Hyper 1.13.1 and hyper-util 0.1.22 in wire tests and rustls 0.23.48
  with AWS-LC in loopback TLS fixtures. The lockfile package count stays
  at 162 including the workspace. The already-locked Tower 0.5.3 becomes
  a direct dependency for the Reqwest connector layer. The fixture key and
  root are for tests only.
- The core reports fixed HTTP/TLS errors without including URLs. Filter
  dependency trace output in production to avoid exposing private request
  metadata. The default configuration uses platform certificate trust,
  verified TLS, 8 GiB per transfer, five redirects, a 15-second connect
  timeout and separate 30-second header and body budgets. The connector
  arms the header deadline after each connection is ready and disarms it
  while the next redirect hop connects. The body deadline runs only while
  waiting for progress. No proxy is configured.

## P1.4 implementation decisions

- Use locked rusqlite 0.43.0 with bundled SQLite 3.54.1 and a dedicated
  queue-owner thread. The declared MSRV is 1.89 based on the resolved Apple
  Silicon graph. The actual validation toolchain is 1.100.1.
- Use a private destination-volume staging directory with randomly named
  exclusive files and recorded device/inode identities. Keep the no-follow,
  atomic no-replace clone for both public download APIs. Files still requiring
  inspection or cleanup retain their storage reservation.
- Persist the Finalizing transition before the worker may publish. P1.4
  deliberately treats an interrupted Finalizing row as an uncertain failure
  and preserves the candidate output. Automatic reconciliation is P1.6.
- Restore valid interrupted transfers as paused. Preserve untrusted staging
  data. Starting a paused job and HTTP Range continuation are outside P1.4.

## P1.5 implementation decisions

- The v2 migration preserves v1 jobs, stage identities and checkpoints. It
  adds retry count, budget and deadline, a one-time fresh-restart allowance,
  and explicit request context and inherited bytes per attempt. Migrated
  incomplete prefixes lack recorded context and restart fresh when resumed.
- A range targets the previously selected effective URL and disables
  redirects. This keeps If-Range scoped to the same resource. A fresh
  generation can resolve the original URL again under the existing redirect
  policy. An invalid range or inconsistent total with matching identity
  fails before any writes.
- A confirmed transient failure can consume a retry only after the writer has
  stopped. An exhausted budget leaves the validated checkpoint available for
  inspection. Failed jobs do not start again through the P1.5 API.
- Promote the already locked Hyper and rustls crates to direct dependencies
  for typed transport error classification. The package versions and enabled
  TLS provider remain the same.

## P1.6 implementation decisions

- Keep the standalone descriptor-based APFS clone and add a recoverable
  managed variant. The managed clone has its own inode. Retain one private
  link to prove ownership, and atomically move another private link using
  exclusive, no-follow Darwin rename. The private staging boundary enables
  source-path validation. A missing private rename source with absent public
  output provides no permission to republish. There is no copy fallback.
- Migrate SQLite to v3. Persist the claim, retired-generation pointer,
  publication anchor and parent identities, and cleanup status. Preserve
  earlier rows and checkpoints. Existing v2 backoffs can contain a clipped
  server delay, so preserve their timestamps and require cancellation before
  replacing those jobs. Preserve legacy completion history and surface
  interrupted legacy Finalizing rows as uncertain.
- Hold claims by directory identity and component bytes within one queue.
  Require kernel no-replace semantics for external writers, other queues
  and APFS-equivalent names. Uncertain intents and unfinished cleanup keep
  their claim and reservation.
- Use WAL with SQLite `synchronous=FULL` and `fullfsync=ON` on macOS.
  `checkpoint_fullfsync` adds nothing when fullfsync is on. Bundled SQLite's
  Darwin VFS tries `F_FULLFSYNC` and can fall back to `fsync`. The file
  adapter separately syncs its regular files and directories and preserves
  an intent when post-rename sync fails. This is a process-crash recovery
  contract. [SQLite pragma documentation](https://www.sqlite.org/pragma.html#pragma_fullfsync)
- Accept a conservative uncertain outcome if the saved directory pathname
  can no longer reopen the same directory after exit. Live moves may be
  resolved by the held descriptor. Unregistered preparation files after
  death before intent commit stay private and require inspection.

## P1.7 implementation decisions

- Freeze fixed-width V1 C records and generation-tagged integer handles.
  The checked-in C header and Rust exports share a declarative definition.
  The build rejects header drift without introducing cbindgen. The FFI uses
  the already locked Tokio dependency for blocking on core commands.
- Return numeric errors and caller-owned snapshot records plus a byte arena
  for paths. Mutation commands report status so a buffer-capacity retry
  never reissues a mutation. Snapshots and list can be read again after
  sizing changes. Unknown progress stays optional in Swift.
- Retain the core coordinator as the sole lifecycle authority. A Swift serial
  dispatch queue runs blocking calls, with async results and active snapshot
  polling. The prototype uses a Swift CLI and leaves app sandbox access and
  SwiftUI to the next milestone.
- Qualify the C and Swift link with the installed Command Line Tools and the
  explicit macOS 15 arm64 target. The standalone native module and examples
  use the Rust product archive and product-local tests. See the
  [native calling contract](ffi.md).

## P1.8 implementation decisions

- Use a direct CLT build script for linking, bundling and signing. An Xcode
  project is unnecessary for local development. The SDK exposes a newer
  SwiftUI State macro without its plugin. The app references the available
  State property wrapper.
- Keep the core and queue schema. Add ABI 1.1 per-download integrity
  expectations while preserving 1.0 layouts and behavior.
- Store preferences separately under private app support and adopt transfer
  settings at next open. Use local filesystem permissions for this ad hoc
  build. App Sandbox access and its bookmark lifecycle remain unqualified.
- Use bounded MainActor presentation and delegate app termination to the
  existing Rust shutdown contract. Graphical smoke checks run with an
  isolated queue and a separately signed test bundle.

### P1.8 Relay presentation refinement

- Use a single scrollable queue with compact status filters, expandable
  search and contextual row actions. Show transfer totals only from
  reported rates. Bring up per-download details and Swift Charts on demand.
- Keep at most 150 measured rate samples for the inspected download in
  memory. Separate chart lines after missing readings or a different
  attempt generation. Keep existing polling and lifecycle decisions in
  the coordinator.
- Keep destination names literal after URL path decoding or explicit
  editing. Rust continues to bind the chosen destination and validate the
  file against any per-job expectations.
- Build the original Relay icon from a Core Graphics master and package its
  standard and Retina sizes with the signed application.

### P1.8 AppKit termination

- Cancel the first Quit request and start asynchronous model shutdown under
  the normal main run loop. Coalesce additional requests while shutdown is
  in flight. Issue a new AppKit Quit only after Rust settlement and handle
  release. A failed settlement leaves the application open and permits a later
  request. AppKit's `.terminateLater` runs a modal loop that can starve the
  MainActor work needed to reply.
- Require the GUI smoke check to reopen and close the same isolated queue
  before permitting normal AppKit termination. Independently require the
  launcher to observe process exit within the existing deadline.
