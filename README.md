# Independent Download Manager

A headless Rust downloader and persistent queue for local APFS on Apple
Silicon macOS. Managed downloads support pause, validated HTTP resume and
bounded retries. Committed publication intents are reconciled when the queue
reopens. A [versioned C ABI and Swift wrapper](docs/ffi.md) expose the same
manager to native clients. Relay Downloads is the local SwiftUI application
for Apple Silicon.

| Directory | Responsibility |
| --- | --- |
| `core/` | Portable Rust library and Cargo integration tests |
| `ffi/` | Versioned C ABI and native static library |
| `apps/macos/` | SwiftUI application, Swift wrapper and native checks |
| `tests/` | Shared fixtures and future cross-process drivers |
| `docs/` | [Architecture](docs/architecture.md), [decisions](docs/decisions.md), [reliability contract](docs/reliability-contract.md), [roadmap and gate results](docs/roadmap.md) |

## Native app

```sh
sh apps/macos/build.sh
open "target/macos/Relay Downloads.app"
```

The Apple Command Line Tools can build the locally signed macOS 15 bundle
with cached Rust dependencies. See the [macOS guide](apps/macos/README.md).

## Headless development

Run Cargo from this repository. The initial host is Apple Silicon with Apple
Command Line Tools and a macOS SDK. The repository sets the default
`MACOSX_DEPLOYMENT_TARGET` to `15.0` and pins Rust 1.100.1 with rustfmt and
Clippy. Use the checked-in lockfile. Run these commands from the product root
on a host that permits local TCP listeners. Add `--offline` to Cargo check,
test and Clippy when dependencies are cached.

```sh
cargo fmt --all -- --check
cargo check --workspace --locked
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```

## Download from the CLI

```sh
cargo run -p download-manager-core --example download -- URL DESTINATION
```

Use a path under an existing destination directory on the same local APFS
volume as the system temporary directory. The CLI accepts optional
`--length BYTES` and `--sha256 HEX` for independently trusted expectations.
Supply one for close-delimited responses. Correctly terminated chunked
responses can complete without either. The CLI prints received and written bytes, elapsed
time, average bytes per second, SHA-256, verification level and destination.

Library consumers call `download(url, path, &config, progress_callback).await`
on a Tokio runtime with I/O and timers enabled. `DownloadConfig` controls
byte limits, timeouts, redirects and trusted expectations. The callback
receives `DownloadProgress`. The operation returns a `DownloadResult` with a
`Verification` level, or a typed `DownloadError`.

## Persistent queue

Use a private queue directory with a stable pathname. The example creates
that directory if its parent exists.

```sh
cargo run --offline --locked -p download-manager-core --example queue -- STORE add URL DESTINATION
cargo run --offline --locked -p download-manager-core --example queue -- STORE pause-run 1
cargo run --offline --locked -p download-manager-core --example queue -- STORE list
cargo run --offline --locked -p download-manager-core --example queue -- STORE resume-run 1
```

Use the number printed by `add` in place of `1`. Press Enter during the
transfer to pause it, then reopen with `list` to see the durable state. Choose
a slow local fixture to exercise the active pause path. The Rust manager API
provides `open`, `add`, `start`, `pause`, `resume`, `cancel`, `list`,
`snapshot` and `shutdown`. Resuming a paused transfer validates its staged
prefix. If the server cannot identify the same representation, the manager
starts a fresh generation. See the [resume architecture](docs/architecture.md#p15-resume-and-retry).
