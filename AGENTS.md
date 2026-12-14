# Independent Download Manager

This repository is the product boundary. A standalone checkout must build and
test using only product files and declared tools and dependencies. Design from
requirements, public protocol specifications, and independently authored tests.
Keep original installers, extracted binaries, analysis projects, reports and raw
dumps outside product development. Preserve the separate research archive.

## Architecture and scope

Use a portable Rust core, a separate C-compatible FFI crate, SwiftUI for macOS
presentation and platform access, and SQLite with rusqlite and bundled SQLite
for metadata. Rust owns HTTP, disk writes, recovery and completion. Document
ownership, errors, threading, shutdown and panic containment at the ABI.
Prevent Rust panics from unwinding across FFI.

Phase 1 covers one HTTP/HTTPS connection per download, pause/resume, cancel,
bounded retries, progress, speed/ETA, persistence, recovery and integrity.
Start on Apple Silicon, with a macOS 15 deployment target pending qualification,
local APFS and local development distribution. Defer Windows, Android,
browser integration, video downloading, multi-connection transfers and dynamic
segmentation. Keep the core independent of Swift, Xcode and research fixtures.

## Reliability rules

- Use checked arithmetic for byte lengths, offsets and counters. Enforce
  configurable download and storage limits even when response length is unknown.
  Handle disk exhaustion during writes, sync, publication and database commits.
- Never combine bytes from different remote representations. Require a strong
  ETag and validated range for resume. Never blindly append a 200 response to a
  partial. Preserve TLS certificate and hostname verification.
- Track received, written and durably checkpointed bytes separately. Maintain
  a running prefix hash during transfer. Rehash on recovery and readback where
  evidence requires it. Never determine success solely from a byte counter.
- Distinguish valid transport completion, length checks, local readback and
  comparison with an independently trusted digest. Apply the rules in
  `docs/reliability-contract.md` before reporting completion.
- Revalidate staged file identity at publication and close replacement races.
  Never silently overwrite unrelated files. Reconcile durable state after
  interruption. Restore interrupted transfers as paused and finish committed
  publication intents automatically when evidence permits.
- Treat signed URLs, credentials, query parameters, paths and download metadata
  as sensitive. Redact logs and restrict access to the DB and its sidecars.
  Claim power-loss durability only after separate storage qualification.

## Workflow

Inspect existing files before edits. Document architecture, alternatives and
deviations in `docs/decisions.md`. Present substantial design changes for
review. Deliver small milestones, run their gates and record actual results
and limitations. Never claim passing tests without evidence. Use deterministic
product-local HTTP/TLS and storage tests. A separately supplied behavioural
harness may supplement testing. Do not commit or push without explicit approval.
