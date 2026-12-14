# Relay Downloads for macOS

Relay Downloads is a local development build for Apple Silicon using the
SwiftUI window and the Rust queue. It targets macOS 15 and builds with the
Apple Command Line Tools. SwiftPM can compile a Swift executable, but the
Cargo archive, signed bundle and platform metadata still need explicit
handling. The build script handles them directly. Full Xcode is unnecessary.

## Build and open

Run from the product root.

```sh
sh apps/macos/build.sh
open "target/macos/Relay Downloads.app"
```

The build uses locked offline Cargo and links the production Rust static
library through its C module. It verifies the Info.plist, arm64 architecture,
minimum macOS version and system framework paths, then applies and verifies
an ad hoc signature. The provisional bundle identifier is
`org.relaydownloads.local`. Notarization, distribution signing and actual
macOS 15 execution remain unqualified.

## App support and destination access

Relay restricts `~/Library/Application Support/Relay Downloads/` to the
current user. Rust owns the `Queue/` directory and its database. The app
atomically replaces its separate mode 0600 `settings.json`. An unexpected
or unreadable settings file is preserved and reported. Preferences keep
the default folder, start behavior and optional retry and timeout settings.
Transfer settings apply on next open. Rust preserves existing job budgets.

Relay checks the chosen folder for access and rejects an existing destination
entry, including a dangling symlink. These checks are advisory. Rust binds
the actual parent directory and enforces atomic no-replace publication
even after a later conflict. If a recorded directory is unavailable, Relay
displays the Rust recovery state and error and preserves candidate files.

The local build has no App Sandbox entitlement. It uses the user's normal
filesystem permissions, including macOS privacy controls. No security-scoped
bookmarks are created or resolved. A future sandboxed build needs an access
record independent of the queue. It must resolve and acquire directory scopes
**before** opening Rust because open can reconcile and publish. It must hold
them through pause, resume and awaited shutdown and release them after
settlement. Renew a stale bookmark only after reacquiring the actual directory.
Missing access or a changed directory requires user review. Rust still checks
directory identity. App Sandbox and App Store operation remain unqualified.
[Apple’s App Sandbox file access guide](https://developer.apple.com/documentation/security/accessing-files-from-the-macos-app-sandbox)

## Acceptance

Run the socket-free app checks, the optional loopback scenarios, or an
isolated AppKit window and shutdown smoke check.

```sh
sh tests/check-macos-app.sh
sh tests/check-macos-app.sh --network
sh tests/check-macos-app.sh --gui
```

The network harness tests the production app model with the real Swift
wrapper, Rust archive and deterministic HTTP fixture. It verifies exact
publication, range resume, retries, cancellation, digest mismatch, late
destination conflicts, graceful quit and restoration after process kill.
The GUI smoke check builds a signed copy with a per-run bundle identifier
and a private queue in its temporary directory. It opens that exact bundle
through LaunchServices as a fresh foreground application. The check scene
disables window restoration and asks SwiftUI to present its main window. A
probe attached to the Downloads view confirms that its AppKit window is
visible and the app queues a fixture. The normal quit path settles the
Rust engine and releases its handle. The check reopens and closes the
isolated queue while the process is still alive, then requires AppKit's
termination callback and launcher-observed process exit. The deadlines
and last-stage reporting remain in place. The production bundle and
queue are outside this path.
[Apple’s application launch configuration](https://developer.apple.com/documentation/appkit/nsworkspace/openconfiguration)

Relay cancels the initial AppKit quit request so the normal main run loop
can service polling cancellation and asynchronous shutdown. Once the
manager settles and releases its handle, Relay requests Quit again and
AppKit can terminate immediately. If settlement cannot be confirmed,
Relay stays open, reports the error and allows a later quit attempt.
[AppKit termination replies](https://developer.apple.com/documentation/appkit/nsapplication/terminate(_:))

For manual interaction, start the following fixture in a socket-enabled
terminal and open the production bundle in a second terminal.

```sh
python3 tests/macos_http_fixture.py --serve
```

- Use **⌘N**. Try an invalid URL and an invalid digest, then choose a writable
  local APFS folder and enter a fresh filename. Check keyboard focus and
  light and dark appearance.
- Start the fixture's **/complete** URL. Enter 8 expected bytes and, optionally,
  the digest from `printf fourteen | shasum -a 256`. Verify the file contains
  exactly `fourteen` and Completed disables its mutating actions.
- Start **/resume** and wait for four written bytes. Pause, check the durable
  count, quit with **⌘Q**, reopen, then resume and compare the final bytes.
- Start **/cancel** and cancel while active. Verify there is no final file.
  Start **/retry** and observe the retry state before publication. Quit
  during **/graceful** and check that the prefix restores paused.
- Queue **/existing** without starting it. Create an unrelated file at its
  destination and then start. Confirm the reported conflict and intact file.
  Try expandable search, horizontal filters, the action menu and saved settings.
- Drop an HTTP or HTTPS link into Relay. It should open a prefilled Add Download
  sheet and wait for confirmation. Double-click a row or press **⌘I** with
  one selected to open its inspector.

See the [native ABI](../../docs/ffi.md) and [qualification record](../../docs/roadmap.md#p18-qualification).


## Appearance and captures

Relay uses a single download list, a cobalt accent, native file-type icons
and system-aware surfaces. The main list keeps lifecycle actions close to the
download. The Add Download sheet keeps trusted length and SHA-256 in Advanced
Options. The inspector shows recent engine speed samples collected only
while that download is inspected. It does not bridge missing readings or
attempt generations. File verification is reported from the engine lifecycle
and errors. The current snapshots do not identify whether a particular
completed job used a trusted digest.

Relay suggests a name from the final URL path segment after URL percent
decoding. Query fields and HTTP filename headers are not used as destination
metadata. An HTML entity in a path or a user-entered filename remains literal.
The user can change the proposed filename before adding the job.

For live light and dark captures in a logged-in, unsandboxed macOS terminal,
run the fixture capture tool from the product root.

```sh
python3 tests/capture-relay-ui.py
```

The tool signs a disposable check bundle, starts a loopback server, and
captures the app's own window and sheet contents. It uses an isolated queue
and writes ten PNGs to a new directory under `target/macos`. Production app
data is outside the capture path. The checked-in SwiftUI views also have
offscreen previews from this refinement under `target/macos/relay-ui-previews`.
Those show replayed snapshots from an isolated Rust in-memory HTTP fixture.
They do not establish live WindowServer interaction.
