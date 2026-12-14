# Managed download ABI v1

The native library exposes the Rust `DownloadManager`. Rust retains control of
the queue, workers, retry and publication. The first qualified target is
Apple Silicon on local APFS. The deployment target is macOS 15.

## Version and exported operations

Import `download_manager_v1.h` in C and `DownloadManagerFFI` in Swift.
`dm_v1_abi_version` returns major and minor in the high and low 16 bits.
This library implements 1.1. A new major uses new symbol names and layouts.
Additive minor releases preserve existing function signatures, record layouts
and numeric values. Clients should tolerate new state, status and warning
values. V1 records use native C layout and must be passed between code built
for the same target. They are neither persistence nor network formats.

| Operation | Contract |
| --- | --- |
| `dm_v1_config_init` | Write one complete V1 record with the current Rust defaults. |
| `dm_v1_open` | Open the private queue and finish startup reconciliation before returning its handle. A null config selects defaults. An optional PEM buffer overrides trust roots without disabling certificate or hostname verification. |
| `dm_v1_add` | Copy the source URL and destination and return a positive, queue-local persistent download ID. |
| `dm_v1_add_with_expectations` | V1.1 add operation. A non-null `dm_expectations_v1` supplies explicit expectations for this job, including an empty set. The size and flags follow the V1 config convention. The original add uses the manager defaults. |
| `dm_v1_start`, `dm_v1_resume` | Wait for Rust to acknowledge the command. Use snapshots for live state and eventual completion. |
| `dm_v1_pause`, `dm_v1_cancel` | Wait for the Rust command to settle. A cancel after a committed publication intent returns `DM_TOO_LATE`. |
| `dm_v1_snapshot`, `dm_v1_list` | Read caller-owned snapshot records and their destination path bytes from one coordinator result. |
| `dm_v1_shutdown` | Wait until active work settles, SQLite closes and the queue lock releases. Concurrent or repeated calls on this handle return its recorded shutdown result. |
| `dm_v1_release` | Invalidate the handle immediately. Release does not wait for shutdown or operations already holding a reference. A repeated release returns `DM_INVALID_HANDLE`. |

The command functions return a stable `uint32_t` from the header. On success
they return `DM_OK`. Error returns contain numeric categories only, including
invalid argument, invalid UTF-8, insufficient capacity, stale handle, closed
manager and the core's domain failures. Workers remain supervised by Rust.
An unexpected closed coordinator is reported as closed. Snapshot error and
publication-warning fields use the same categories. Neither the ABI nor the
Swift wrapper exposes source URLs, authentication parameters, panic payloads,
SQLite messages or detailed OS errors as diagnostic strings.

## Buffer and handle ownership

- The process-local opaque handle is a nonzero integer token. A mutex protects
  the registry. The token includes a generation that advances on reuse.
  Exhausted generations retire their slots. Operations take a strong reference
  before releasing the registry lock. If release wins that lookup race, the
  call returns `DM_INVALID_HANDLE`. Operations that already hold a reference
  retain the original manager until return.
- After release, dropping the final core reference requests shutdown. Await
  successful shutdown **before** release if immediate queue reopen matters.
  A command racing shutdown is ordered by the core. A Swift task cancelled
  after submission does not cancel a native command. Use the explicit pause
  or cancel operation for a download.
- Input string lengths are byte counts. Paths and URLs must be nonempty
  UTF-8 with no embedded NUL. Pass a readable initialized byte range valid
  until the call returns. Rust copies it before dispatching to the core.
  The optional PEM uses raw bytes. Zero length selects default trust.
- A non-null config must have a readable first `uint32_t` for its `size`
  field. The V1 size selects the full initialized aligned record. Unknown size
  or flag bits return `DM_INCOMPATIBLE_ABI`. Durations use milliseconds.
  The trusted-length flag distinguishes an expected length of zero from absent.
- For scalars and records passed as outputs, supply aligned, writable storage
  of the declared size. Inputs and outputs must remain valid for the full
  call. Keep all output ranges disjoint from each other and from input memory.
  The library performs basic null, size and alignment checks. Arbitrary
  non-null foreign pointers cannot be made safe by those checks. Invalid memory
  access and process aborts are outside the unwind barrier.
- For list, provide record capacity in records and path capacity in bytes.
  A buffer of either kind may be null when its capacity is zero. For
  snapshot, a one-record output is required even while probing for path size.
  Both operations always require their count outputs. On `DM_BUFFER_TOO_SMALL`
  only the required lengths are written. Retry the read using suitably sized
  buffers. The counts belong to the particular read and can change on retry.
  Other failure statuses provide no output data.
- A successful read writes exactly the indicated record count and bytes.
  Each record identifies its path by byte offset and length into the supplied
  arena. Path data contains native filesystem bytes on macOS with no
  terminator. This preserves a directory rename whose resulting path cannot
  be represented as UTF-8. Swift exposes the bytes and a lossless optional
  UTF-8 string. Treat paths as private data.
- Record flags distinguish unavailable totals, rates, ETA and retry deadlines
  from zero values. ETA is represented in whole milliseconds.
  The received, written and durable counts report different stages of progress.
  A read does not change the download state.

The public ABI exports catch unwinding Rust panics and return `DM_PANIC`.
This uses the build's unwind configuration and does not replace the embedding
process's Rust panic hook. It cannot recover from native faults, invalid
foreign memory or process aborts. A panic return alone cannot determine whether
a command reached the coordinator. Re-read the relevant state before retrying.

## Execution model

C entry points are synchronous and can block. Invoke commands on foreign
worker threads, outside a running Tokio runtime. The ABI drives the manager
command futures through a process-wide Tokio handle with no I/O or timer
driver. Existing core threads still own the coordinator, networking and
storage. C callers can use the same handle concurrently and should use
separate output buffers.

`ManagedDownloadClient` provides typed Swift state, snapshots, configuration
and errors. A utility-priority serial dispatch queue owns each native
handle and runs every blocking operation. The async wrapper resumes its
caller through a checked continuation. No Swift state machine decides
download outcomes. A progress stream polls a selected job about every
200 ms while active, uses a latest-value buffer and ends when that job
stops being active. Ending observation leaves the download under Rust
ownership. Await `shutdown()` and then `release()` for orderly close.

When a future sandboxed app gets a security-scoped URL, it must retain native
access to the queue and destination directories for all work using those
paths, including recovery at open and settlement at shutdown. Resolve
stored bookmarks and arrange access before opening the manager. This wrapper
passes paths and does not acquire security scopes or manage bookmarks.
Keep any required scope active even when request tasks or progress observers
are cancelled.

## Build and link

The selected Apple Command Line Tools provide the compiler, SDK and native
linker. From the product root run:

```sh
sh tests/check-native-ffi.sh
```

The script builds the locked Rust `staticlib` for `aarch64-apple-darwin`
with `MACOSX_DEPLOYMENT_TARGET=15.0`, builds a Swift module and links both real
consumers. For downstream C builds, use `-I ffi/include` and the archive at
`target/aarch64-apple-darwin/debug/libdownload_manager_ffi.a`. Link
Security, CoreFoundation and iconv with the standard macOS compiler driver.
The driver supplies the system libraries. The bundled SQLite comes from the
Rust archive. For a separate Swift consumer, use both `-I ffi/include` and
`-I target/ffi`, import `ManagedDownloadClient` and link
`target/ffi/libManagedDownloadClient.a` followed by the Rust archive and
the same system libraries. For application targets that own the Swift source,
include `apps/macos/Sources/ManagedDownloads.swift` in the target and make
the Clang module map discoverable via the include path.

A socket-enabled end-to-end run also uses Python 3 from the local toolchain
for the deterministic fixture:

```sh
sh tests/check-native-ffi.sh --network
cargo test --offline --locked --workspace -- --nocapture
```

The fixture verifies the C and Swift clients' Range and If-Range requests.
It lets each client read part of a body, pause, reopen and resume to exact
published bytes, then exercises active cancellation and `TooLate`.

## Header maintenance

`ffi/abi/v1.rs` is the single declaration of values, layouts and exported
signatures. The library expands it into Rust definitions. The dependency-free
build script renders the C header and refuses a stale checked-in copy.
The C and Rust tests also check the ABI's size, alignment and field offsets.
A pinned cbindgen dependency would duplicate this role for the current scope.
To regenerate the checked-in header after a deliberate declaration change:

```sh
mkdir -p target/ffi
rustc --edition=2024 ffi/build.rs -o target/ffi/render-header
target/ffi/render-header --emit-header > target/ffi/download_manager_v1.h
cp target/ffi/download_manager_v1.h ffi/include/download_manager_v1.h
```

## Qualification record

The user closed P1.6 by running the complete locked offline workspace suite
on the development Mac. They reported 58 core, 27 loopback and one public API
test, for **86 passed, zero failed and zero ignored**. The P1.7 gates and this
milestone's coverage are recorded in the [roadmap](roadmap.md#p17-qualification).
Actual macOS 15 execution and power-loss durability remain open release
qualification work.

### P1.7 acceptance

The user reported **94 passed, zero failed, zero ignored** across 58 core,
27 loopback, one public API and eight FFI tests. Their
`sh tests/check-native-ffi.sh --network` run passed all four native checks
for ABI layout, typed snapshots, polling, queue restoration and both
active-transfer paths with pause, resume, cancellation and TooLate.
These are user-provided results.
