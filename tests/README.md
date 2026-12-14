# Test layout

Cargo discovers Rust integration tests in each crate's `tests/` directory.
`core/tests/public_api.rs` compiles as a downstream crate and imports the core
without any FFI or Swift dependency. Run it in isolation with
`cargo test -p download-manager-core --test public_api --locked`.

The first loopback fixtures live in `core/tests/loopback.rs`. The PEM chain
and server key in `core/tests/fixtures/` are fixed local test material. They
are never used for production trust. The core also runs in-memory HTTP wire
tests without opening a TCP listener.

Use this shared directory for future subprocess crash tests. Cover range
validation, resource changes, pause and cancel races, and restart at
publication boundaries. Internet access and sibling research files are
unnecessary for the tests.

For a schema-only check, run `sh tests/check-queue-schema.sh` from the product
root. Set `SQLITE_BIN` to use another SQLite CLI that supports strict tables.
This check uses a disposable database and exercises transactional migration,
reopen, guarded concurrent start, invalid state transitions and checkpoint
constraints. It does not run the Rust coordinator or bundled SQLite.

## Native integration

`sh tests/check-native-ffi.sh` builds and runs the C and Swift consumers with
the production Rust archive. Add `--network` in a terminal that permits
loopback listeners to test active transfers, persistence, resume and cancel.
The fixture uses Python 3 only for the local HTTP server. See the
[native ABI contract](../docs/ffi.md).

## macOS app

`sh tests/check-macos-app.sh` builds the app and runs socket-free app model
checks. Add `--network` for local HTTP scenarios or `--gui` for an isolated
window and AppKit termination smoke test. The GUI check uses LaunchServices
in a logged-in macOS desktop session. It builds only a disposable app and
retains its stage report on failure. See the [manual checklist](../apps/macos/README.md#acceptance).
