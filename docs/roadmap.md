# Phase 1 roadmap

Each milestone ends at its explicit gate. Record command, target, result and
remaining limitations. The initial implementation milestone is headless.

| Milestone | Scope and prerequisites | Automated acceptance gate | Principal risk |
| --- | --- | --- | --- |
| P1.2 scaffold and qualification | Official stable Rust, CLT/SDK, independent repo, workspace, consumer test and dependency review. | Run a minimal Rust binary, pin the tested compiler, generate the lockfile, inspect target features and pass all four workspace gates below. | Toolchain access, native TLS dependencies and actual MSRV. |
| P1.3 headless full transfer | After P1.2 and approval, implement one HTTP/HTTPS GET, bounded writes, framing validation, verified staging and no-replace publication. | Local HTTP/TLS fixtures deliver exact empty, known-size and chunked files. Invalid URL, bad certificate, truncation, disk-full and destination conflict yield typed errors and preserve unrelated files. | Ambiguous EOF and staged-file replacement. |
| P1.4 durable queue and pause | Implement bundled SQLite, lifecycle commands, persistent staging, checkpoints and conservative restart recovery. | Kill/reopen around a committed checkpoint, preserve altered files, enforce the publication boundary and run the full loopback suite on a socket-enabled Mac. | Disk and metadata may persist at different times. |
| P1.5 conditional resume and retries | Add If-Range, strict 206 handling, generation replacement, bounded retries and progress. | Script valid resume, server 200, 416, changed representation, stalled I/O and cancellation barriers. Output is exact or the job records an explicit failure. | Misleading validators and stale writers. |
| P1.6 recoverable publication | Qualify APFS object identity, user-access boundaries, durable intents and exclusive publication. | Race external writers and stage replacement. Inject failures on either side of intent, publish and commit. Repeated restart converges without clobbering user files. Qualify power loss separately. | Atomic namespace operations and storage flush semantics. |
| P1.7 C ABI and Swift client | Expose versioned handles, generated headers, snapshots and panic containment. Add a headless Swift wrapper. | C and Swift consumers exercise invalid tokens, buffer sizing, concurrency, injected panics and repeated shutdown. | Lifetime, ABI drift and late events. |
| P1.8 macOS client | Add SwiftUI, local destination access, settings, graceful quit and ad hoc packaging. | App tests cover persistence, user controls, verification labels, fixture downloads and AppKit quit. Qualify the oldest supported OS separately. | Lost directory access and deployment compatibility. |

## P1.2 execution record

Host reported macOS 27.2.1, arm64, with CLT SDK 27.2. Available space before
provisioning was 79,200,000 KiB (75.5 GiB). The official distribution hostname
failed DNS resolution in the shell. The normal escalation mechanism rejected
the proposed official installer command before execution. Rustup, rustc and
Cargo version/host checks could not start. A minimal Rust compile attempt
exited 127, so there is no Rust runtime result.

| Command | Actual outcome |
| --- | --- |
| `cargo generate-lockfile` | Exit 127, cargo unavailable |
| `cargo fmt --all -- --check` | Exit 127, cargo unavailable |
| `cargo check --workspace --locked` | Exit 127, cargo unavailable |
| `cargo test --workspace --locked` | Exit 127, cargo unavailable |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Exit 127, cargo unavailable |

A minimal C program compiled and linked with Apple Clang targeting arm64
macOS 15.0, and ran on this host with exit 0. `vtool -show-build` reported
`minos 15.0` and SDK 27.2. This covers the native compiler/linker only.
Executing on macOS 15, the Rust build, the consumer test and the provider
build all remain unverified.

**P1.2 closed after manual provisioning.** On aarch64-apple-darwin we verified
rustup 1.29.3, rustc/Cargo 1.100.1, rustfmt 1.11.0 and Clippy 0.1.100.
A Rust smoke binary compiled and ran. Cargo validated the v4 lock offline.
Format check, locked workspace check/test and all-target Clippy with
warnings denied each exited zero. One consumer integration test passed.
Cargo separately warned about unused scaffold dependencies reqwest, sha2,
thiserror and the FFI crate's core dependency. No lint suppression was used.
The linked consumer executable records a minimum OS of 15.0. Execution on
15.0 itself remains a distribution qualification.

## P1.3 execution record

The pinned Rust 1.100.1 toolchain on arm64 built the library and example
offline. The example's Mach-O records minimum macOS 15.0 and SDK 27.2.

| Gate | Observed result |
| --- | --- |
| `cargo fmt --all -- --check` | Passed |
| `cargo check --workspace --locked --offline` | Passed |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | Passed |
| `cargo test --workspace --locked --offline --lib --test public_api` | 11 core tests and one standalone consumer test passed |
| `cargo test --workspace --locked --offline` | Exit 101. All 11 core tests and the invalid-URL loopback suite entry passed. The other 18 loopback cases could not bind and failed before making a request. |

The sandbox returned `EPERM` for binding `127.0.0.1`. TLS success,
certificate rejection and redirect policy still require actual socket tests.
Outside the sandbox, from the product root, run
`cargo test --offline --locked -p download-manager-core --test loopback`,
then `cargo test --offline --locked --workspace`. The suite uses fixtures only.
Cargo's unused core dependency warning in the empty FFI crate is expected.
The prior unused-dependency warnings from the core are gone.

The in-memory wire tests exercise the installed Hyper HTTP/1 parser and transfer
body handling. They also qualify byte-for-byte output, full-disk write error
propagation via injection, digest checking, stage cleanup and no-replace
publication on the host APFS volume. They do not qualify power-loss durability.
P1.3 has since been accepted. The acceptance result appears below.

### P1.3 final acceptance review

**Acceptance remains open.** The review confirmed a final-component symlink
publication defect. The production path is unchanged.

- Re-ran `cargo test --workspace --locked --offline --lib --test public_api`.
  All 11 core tests and the consumer test passed. The separate TCP/TLS suite
  was not rerun in the sandbox. The earlier 18 bind failures remain
  unqualified cases. Run the two socket-enabled commands above on local APFS.
- A temporary socket-free fixture passed through locked Hyper 1.13.1 and
  Reqwest 0.13.5. Clean chunking and chunking with a conflicting wire length
  both exposed the same transfer encoding, no Content-Length, no exact size
  hint, identical decoded bytes and clean completion. The fixture was removed.
  Existing fixtures reject short fixed bodies, malformed chunks and missing
  terminal chunks even with trusted length. The current independent-evidence
  requirement reduces uncertainty about the payload. It cannot enforce
  rejection of all dual-header replies. A strict framing policy needs upstream
  rejection or exposure before normalization. A policy permitting Hyper's
  transfer-encoding precedence for this non-pooled client requires approval
  and a separate framing acceptance case.
- A local APFS system-call probe observed mode 0600 and zero links for the
  anonymous stage and mode 0600 for a clone into a fixture directory.
  Flags zero returned EEXIST for a regular destination but followed a
  dangling final symlink and created its target. CLONE_NOFOLLOW_ANY rejected
  the symlink and allowed a new regular destination in the same probe.
  This was a primitive-level check on the current host. The engine fix and
  macOS 15 test remain pending.
- A separate directory rename in that probe showed that publication stays
  with the open directory after the original pathname is reused. The
  product currently returns the original path. Selection of a stable
  directory capability and result-path semantics need an explicit contract.
- Source inspection found that Reqwest's body timer keeps running during
  writes and progress callbacks. The in-memory fixtures cover only the outer
  body timer. Dropping a future while its blocking publication worker is
  running also does not stop that worker. Neither scenario was executed in
  the product path during this review.

The APFS probes did not qualify inherited ACLs, non-APFS behavior, crash
recovery or power-loss durability.

### P1.3 corrective validation

- Formatting, locked offline workspace check and all-target Clippy with
  warnings denied passed. The placeholder FFI crate still emits its expected
  unused core dependency warning.
- 20 core tests, the consumer test and the socket-free invalid-URL case
  passed. The APFS regressions checked an existing file, preexisting and late
  dangling symlinks, a competing writer, directory replacement and removal,
  and a failed clone that preserved existing directory contents.
  Wire tests covered normalized chunking, malformed and truncated bodies,
  close-delimited evidence, stalls and local write or callback delays. Timer
  and error-mapping tests covered header deadline transitions and URL redaction.
- The workspace test binaries and all 24 loopback cases compiled offline.
  The 23 socket-dependent cases remain unexecuted after the corrections.
  They include accepted and rejected redirect boundaries, a downgrade
  listener that must receive no connection, trusted TLS and wrong-host
  rejection, slow headers, slow callback processing and real body stalls.
  Use the socket-enabled commands above for final acceptance.

The corrective run covers the current host only. macOS 15 execution and
power-loss durability remain unqualified.

### P1.3 acceptance

**Accepted and closed.** The user reported running the complete locked,
offline workspace suite outside the sandbox on the development Mac. Their
results were 20 core tests, 24 loopback tests and one public API test, for
**45 passed, zero failed and zero ignored**. This was a user-run acceptance
result.

## P1.4 qualification

The earlier provisioning attempt was blocked because there was no cached
rusqlite release and the shell could not resolve the registry. The user
provisioned the dependency in a network-enabled terminal. The resumed
offline build confirmed `rusqlite` 0.43.0 and `libsqlite3-sys` 0.40.0 with
bundled SQLite 3.54.1. The resolved Apple Silicon graph declares a maximum
MSRV of 1.89, now recorded in the workspace manifest. Validation used the
pinned Rust 1.100.1 toolchain.

- Formatting, offline locked workspace check and all-target Clippy with
  warnings denied passed. The existing unused FFI placeholder dependency
  warning remains.
- 32 core tests, one public API test and the socket-free invalid-URL case
  passed. The manager tests exercised the bundled migration, queue ownership,
  checkpoint thresholds, command races, failed commits, substituted stages,
  restart outcomes and cancellation around the publication grant. A child
  process was killed with an active checkpoint. Reopening restored the
  recorded four-byte prefix as Paused. This was process termination, with no
  power-loss qualification.
- The standalone schema script passed against the system CLI. The queue
  example built and showed the same queued ID from a separate invocation.
- All 25 loopback cases compiled. The 24 socket-dependent cases, including
  the new managed HTTPS publication and reopen case, remain to be run.
  The previous 45 accepted P1.3 cases remain in the suite.

Run from the product root outside the sandbox:

```sh
cargo test --offline --locked -p download-manager-core --test loopback
cargo test --offline --locked --workspace
```

P1.4 has since been accepted. macOS 15 execution, broader filesystem
support and power-loss durability remain unqualified.

### P1.4 acceptance

**Accepted and closed.** The user ran the locked offline workspace suite on
the development Mac and reported **58 passed, zero failed and zero ignored**.
The total comprises 32 core, 25 loopback and one public API test. These are
user-provided results.

## P1.5 qualification

- Formatting, locked offline workspace check and all-target Clippy with
  warnings denied passed. The existing FFI scaffold dependency warning
  remains. The schema script and queue example build also passed.
- 44 core tests, one public API test and the socket-free invalid-URL case
  passed. New deterministic cases cover v1 migration, validated resume across
  reopen, sequential subranges, invalid intervals, fallback on changed or
  missing identity, 416 without EOF evidence, full-file digest verification,
  interrupted bodies, retry exhaustion and cancelling persisted backoff.
- All 27 loopback cases compiled. The 26 socket-dependent cases were not
  rerun in the restricted sandbox. The two added real-client cases cover
  request headers and exact bytes after pause/reopen or disconnect, and
  certificate failure without retry. The 58 P1.4 cases remain in the suite.

For acceptance, run from the product root in a socket-enabled terminal:

```sh
cargo test --offline --locked -p download-manager-core --test loopback
cargo test --offline --locked --workspace
```

### P1.5 acceptance and follow-up

**Accepted by the user on December 11.** The complete locked offline
workspace suite on the development Mac reported 44 core tests, 27 loopback
tests and one public API test. The user reported **72 passed, zero failed,
zero ignored**. This was a user-run acceptance result.

The follow-up preserves the full server Retry-After deadline, including
across a lower retry cap or restart. Fresh-generation retirement persists
independently of the new generation. The P1.6 qualification run below also
closes the P1.5 follow-up.

## P1.6 qualification

Startup reconciles committed managed publication intents. Kill barriers and
injected failures exercise the database and actual local APFS adapter.
Process termination is distinct from power-loss qualification. See
[publication and crash windows](reliability-contract.md#publication-and-crash-windows).


| Gate | Observed on the development Mac in the sandbox |
| --- | --- |
| `cargo fmt --all -- --check` | Passed |
| `cargo check --offline --workspace --locked` | Passed |
| `cargo clippy --offline --workspace --all-targets --locked -- -D warnings` | Passed. Cargo still reports the existing unused FFI scaffold dependency. |
| `cargo test --offline --workspace --locked --lib --test public_api` | 58 core tests and one public API test passed. |
| `cargo test --offline --locked -p download-manager-core --test loopback invalid_urls -- --exact` | One test passed. |
| `cargo test --offline --workspace --locked --doc` | Passed with no doctest cases. |
| `cargo test --offline --workspace --locked --no-run` | Passed. All 27 loopback cases compiled. |
| `sh tests/check-queue-schema.sh` | Passed. Bundled SQLite migration from v1 and v2 is also covered by the Rust tests. |

The P1.6 suite adds 14 core regressions and preserves the 72 accepted P1.5
tests. Child processes were killed before and after intent, directly after
rename, on both sides of the completion commit, during repeated recovery and
during HTTP 200 and changed-ETag fresh transitions. The tests checked
independent payload bytes and file identity. SQLite deferred-constraint
failures exercised transaction rollback. The storage sync failure was injected.
Existing tests still verify cancellation on both sides of the intent.

The sandbox returned `EPERM` for a loopback bind. The 26 socket-dependent
cases await execution outside the sandbox. Run from the product root in a
socket-enabled macOS terminal:

```sh
cargo test --offline --locked --workspace -- --nocapture
```

P1.6 is ready for that acceptance run. The local run covers process
termination on APFS. macOS 15 execution and power-loss durability remain
open qualification items.


### P1.6 acceptance

**Accepted and closed.** The user ran the complete locked offline workspace
suite on the development Mac and reported **86 passed, zero failed and zero
ignored** across 58 core, 27 loopback and one public API test. These are
user-provided results.

## P1.7 qualification

The [native ABI contract](ffi.md) records the calling, linking and ownership
requirements and links back to these results.

The development Mac ran macOS 27.2.1 on arm64 with Rust and Cargo 1.100.1.
The selected Command Line Tools 27.2 provided Swift 6.4.2, SDK 27.2, Apple
Clang 21.0.0, ld 27106.1, libtool, ar and nm. The selected CLT directory
does not provide a usable `xcodebuild`. Full Xcode was unnecessary for this
build and test. Both executable Mach-O records specify macOS 15.0 and SDK
27.2. Runtime tests ran on the installed macOS 27.2.1 host.

| Gate | Observed result |
| --- | --- |
| `cargo fmt --all -- --check` | Passed |
| `cargo check --offline --workspace --locked` | Passed |
| `cargo clippy --offline --workspace --all-targets --locked -- -D warnings` | Passed. The prior unused FFI dependency warning is gone. |
| `cargo test --offline --locked --workspace --lib --test public_api` | 58 core, eight FFI and one public API test passed. |
| `cargo test --offline --locked -p download-manager-core --test loopback invalid_urls -- --exact` | One passed. |
| `cargo test --offline --locked --workspace --doc` | Passed with no doctest cases. |
| `cargo test --offline --locked --workspace --no-run` | Passed. All 27 loopback cases compiled. |
| `sh tests/check-queue-schema.sh` | Passed. |
| `sh tests/check-native-ffi.sh` | C and Swift both compiled, linked and ran with the production static library. The C consumer checked ABI layout and queue restoration. The separate Swift module exercised queue reopen, typed snapshots, progress polling, cancellation, error redaction and the distinction between zero and unknown totals. |

Eight FFI tests cover version and layout, invalid input and handles,
buffer sizing, repeated and concurrent shutdown, in-flight ownership during
concurrent release, a contained panic, status mapping and snapshot conversion.
The archive exports all 12 declared `dm_v1_*` symbols. The full workspace
retains all 86 P1.6 tests and adds the eight FFI tests.

The loopback bind probe returned `EPERM`. The 26 socket-dependent Rust cases
and both native active-transfer cases await the following commands from a
socket-enabled terminal in the product root:

```sh
cargo test --offline --locked --workspace -- --nocapture
sh tests/check-native-ffi.sh --network
```

P1.7 is ready for this acceptance run. Actual macOS 15 execution, app sandbox
access and power-loss durability remain unqualified.


### P1.7 acceptance

**Accepted and closed.** The user ran the complete workspace suite on the
development Mac and reported **94 passed, zero failed, zero ignored** across
58 core, 27 loopback, one public API and eight FFI tests. The user also ran
`sh tests/check-native-ffi.sh --network`. All four native checks passed for
C ABI layout and queue persistence, Swift runtime and polling, and both
active-transfer paths with pause/resume, cancellation and TooLate.
These are user-provided results.

## P1.8 qualification

Relay Downloads is the first native SwiftUI app. The [macOS guide](../apps/macos/README.md)
contains the launch command, filesystem access boundary and manual checklist.

The development host was macOS 27.2.1 on arm64 with Rust and Cargo 1.100.1,
Swift and SwiftPM 6.4.2, Command Line Tools and SDK 27.2, and ld 27106.1.
Full Xcode was unnecessary. The CLT build produced and verified the ad hoc
signed `target/macos/Relay Downloads.app`. The executable is arm64,
links standard macOS frameworks and the Rust static archive, and declares
macOS 15.0 in both its Mach-O and Info.plist.

| Gate | Observed result |
| --- | --- |
| Formatting, locked offline workspace check and all-target Clippy | Passed. |
| `cargo test --offline --locked --workspace --lib --test public_api` | 58 core, nine FFI and one public API test passed. |
| Socket-free Rust invalid-URL case | Passed. A total of 69 Rust tests executed successfully in the sandbox. |
| Locked workspace doctests, build of all test binaries and schema check | Passed. The 27 loopback tests compiled. |
| `sh tests/check-native-ffi.sh` | The C and Swift socket-free integration checks passed with the V1.1 archive. |
| `sh tests/check-macos-app.sh` | Four app checks passed covering presentation and validation, destination access and settings, polling and shutdown, and the production FFI queue and reopen. |
| `sh tests/check-macos-app.sh --gui` | The isolated signed bundle compiled. The process aborted during AppKit registration before app startup in the sandbox. No window or interaction result was verified. |

The sandbox loopback bind probe returned `EPERM`. The 26 socket-dependent
Rust cases and the active-transfer C, Swift and app cases await execution
outside the sandbox. On the development Mac run:

```sh
cargo test --offline --locked --workspace -- --nocapture
sh tests/check-native-ffi.sh --network
sh tests/check-macos-app.sh --network
sh tests/check-macos-app.sh --gui
```

P1.8 is ready for this acceptance run and the manual GUI checklist. macOS 15
execution, App Sandbox access, distribution signing and power-loss
durability remain unqualified.


### P1.8 final acceptance corrections

The user ran the full acceptance sequence on the development Mac. They
reported **95 of 95 Rust tests passed**, all four native integration checks
passed, all six application integration checks passed, and application build
and signing passed. They independently confirmed that the production app
opens normally. Their original smoke run failed with
`Bundle check: Relay window did not become visible`. These are user-provided
results.

The old smoke process had reached queue open. It invoked the bundle executable
as a subprocess and required a window with exact title text among all AppKit
windows. Its fixed test bundle identifier also allowed window state from a
prior smoke run. The error did not establish whether the specific Downloads
scene was missing, hidden, restored closed, or visible with another title.

The corrected harness launches a new bundle with LaunchServices, requests
foreground activation, and gives each run a unique bundle identifier,
private support directory and non-restoring test scene. It observes the
actual Downloads view's AppKit window and checks that it is visible with the
app unhidden and the window unminimized. It requires a recorded result after
the isolated queue settles and the check process terminates. The production
executable's hash and signature were verified before and after the GUI path.

The correction pass reran formatting, locked offline compilation, Clippy,
the schema check, and 69 socket-free Rust tests. All passed. Both socket-free
native integration checks and all four socket-free app checks also passed.
All Rust test binaries compiled, including the loopback suite.

In the sandbox the corrected check app built and signed. LaunchServices
returned `NSCocoaErrorDomain 259` with underlying OSStatus `-10827` before
app startup. The corrected smoke still needs a pass in a logged-in,
unsandboxed macOS terminal. Run from the product root:

```sh
sh tests/check-macos-app.sh --gui
```

The separate minimal/premium UI amendment was not available in the product
documentation or conversation. Against the available clean, understated
SwiftUI brief, source review identified the repeated Add control in the
empty state, four lifecycle controls that remain visible when disabled,
and an idle Speed column filled with placeholders as possible sources of
visual density. No UI redesign was made. Visual interaction and exact
amendment conformance were not verified.

### P1.8 premium UI refinement

The signed Apple Silicon application builds at
`target/macos/Relay Downloads.app` with a macOS 15 deployment target. The
refinement is Swift-side. It keeps the same Rust lifecycle, queue, ABI and
bounded polling. Queue browsing, advanced add options, URL drop and the
on-demand inspector were refined. The application now packages an original
Relay icon.

The 95 Rust tests, four native integration checks and six app integration
checks from the user-provided acceptance run were preserved. This pass
ran formatting, locked check, Clippy, the schema check, 69 socket-free Rust
tests, both socket-free native checks, and five socket-free app checks.
The new app check covers filename handling, contextual actions, aggregate
activity and bounded chart samples. All executable checks passed.

Ten offscreen PNG views in `target/macos/relay-ui-previews` show the empty
state, active and completed lists, Add Download and the inspector in both
appearances. The displayed transfer measurements came from a disposable
in-memory Rust HTTP test fixture. The sandbox refused the live loopback
capture with `EPERM`. The corrected GUI bundle compiled and signed, but
LaunchServices again returned OSStatus `-10827` before launch. Desktop
behavior and live captures await the [macOS acceptance commands](../apps/macos/README.md#acceptance).

### P1.8 final GUI termination correction

The user ran the latest acceptance suite on the development Mac. They
reported **95 of 95 Rust tests passed**, all four native integration checks
passed, all seven application integration checks passed, and application
build and signing passed. The GUI smoke check confirmed a visible Downloads
window and the isolated queue. It timed out waiting for process exit, with
the last report `visible Downloads window and isolated queue verified`.
These are user-provided results.

The retained `target/macos/check.psLHAV` report ends immediately before the
quit request. A read-only inspection of a copy of its SQLite files confirmed
the queued fixture. In a separate AppKit probe, the old `.terminateLater`
path moved the event loop into `NSModalPanelRunLoopMode`. The MainActor
shutdown task began only after a diagnostic timer canceled that modal quit.
The production delegate used the same termination path as the isolated app.
The stall occurs before Rust settlement and the launcher's exit check.

Relay now cancels the initial Quit request, awaits the existing model and
Rust shutdown and handle release, and requests Quit again. A gated regression
exercises the initial and repeated replies and verifies that the final Quit
is allowed after release. The GUI check now also reopens and closes the
isolated queue before allowing exit, with separate milestones for settling
Rust and checking queue ownership. It still requires an AppKit termination
callback and launcher-observed exit within the existing deadlines.

Formatting, locked offline workspace check, all-target Clippy, 69
socket-free Rust tests, two socket-free native checks and five socket-free
app checks passed in this pass. The production app built and signed.
A headless AppKit child using the production quit bridge and Rust-backed
model reopened its queue before `applicationWillTerminate` and exited
normally with status 0. The signed GUI check built, but this sandbox
returned Cocoa error 259 with underlying OSStatus `-10827` from
LaunchServices before startup. Desktop verification of the new quit path
remains pending in a logged-in, unsandboxed macOS terminal:

```sh
cargo test --offline --locked --workspace
sh tests/check-native-ffi.sh --network
sh tests/check-macos-app.sh --network
sh tests/check-macos-app.sh --gui
```
