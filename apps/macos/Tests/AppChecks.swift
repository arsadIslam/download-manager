import AppKit
import CryptoKit
import Darwin
import Foundation
import ManagedDownloadClient

private struct CheckFailure: Error, CustomStringConvertible {
    let description: String
}

private func check(_ condition: Bool, _ description: String) throws {
    if !condition { throw CheckFailure(description: description) }
}

private func rejects(_ expected: AppIssue, _ operation: () throws -> Void) throws {
    do { try operation() }
    catch let error as AppIssue {
        try check(error == expected, "wrong validation category")
        return
    }
    throw CheckFailure(description: "unexpectedly accepted invalid input")
}

private actor Latch {
    private var open = false
    private var waiters: [CheckedContinuation<Void, Never>] = []
    func wait() async {
        if !open { await withCheckedContinuation { waiters.append($0) } }
    }
    func release() {
        open = true
        waiters.forEach { $0.resume() }
        waiters.removeAll()
    }
}

private actor GatedQueue: QueueConnection {
    let pollStarted = Latch()
    let finishPoll = Latch()
    let shutdownStarted = Latch()
    let finishShutdown = Latch()
    private var readCount = 0
    private var activeReaders = 0
    private var readerPeak = 0
    private var paused = false
    private var released = false

    func rows() async -> [QueueRow] {
        readCount += 1
        activeReaders += 1
        readerPeak = max(readerPeak, activeReaders)
        defer { activeReaders -= 1 }
        if readCount == 2 {
            await pollStarted.release()
            await finishPoll.wait()
        }
        return [QueueRow(id: DownloadIdentifier(rawValue: 1)!,
                         state: paused ? .paused : .downloading, destination: "/fixture/Sample.bin")]
    }

    func add(_ request: DownloadRequest) async throws -> DownloadIdentifier {
        throw CheckFailure(description: "unexpected fake add")
    }

    func apply(_ action: QueueAction, to id: DownloadIdentifier) async throws {
        try check(action == .pause, "unexpected fake command")
        paused = true
    }

    func shutdown() async {
        await shutdownStarted.release()
        await finishShutdown.wait()
    }

    func release() async { released = true }

    func observations() -> (reads: Int, peak: Int, released: Bool) { (readCount, readerPeak, released) }
}

@main
@MainActor
struct AppChecks {
    static func main() async throws {
        let arguments = CommandLine.arguments
        guard arguments.count >= 3 else { throw CheckFailure(description: "missing app check mode") }
        let root = URL(fileURLWithPath: arguments[2], isDirectory: true)
        switch arguments[1] {
        case "--offline":
            try presentation(root)
            try refinedPresentation(root)
            try files(root)
            try await polling(root)
            try await queueRestoration(root)
        case "--network":
            try await network(root, base: arguments[3])
        case "--interrupt":
            try await interrupt(root, base: arguments[3])
        case "--restore":
            try await restoreInterrupted(root)
        default:
            throw CheckFailure(description: "unknown app check mode")
        }
    }

    private static func presentation(_ root: URL) throws {
        let id = DownloadIdentifier(rawValue: 7)!
        var row = QueueRow(id: id, state: .verifying, destination: root.appendingPathComponent("My Report.txt").path,
                           received: 8, written: 8, durable: 4)
        try check(row.fraction == nil && row.etaLabel == nil && row.speedLabel == nil, "unknown metrics")
        row.total = 8
        try check(row.fraction == 1 && row.state.label == "Verifying", "full progress looks complete")
        try check(row.received == 8 && row.written == 8 && row.durable == 4, "byte domains merged")
        try check(QueueFilter.active.includes(row) && !QueueFilter.completed.includes(row), "active filter")
        try check(row.matches("report") && !row.matches("unrelated"), "case-insensitive filename search")

        let allowed: [(DownloadState, Set<QueueAction>)] = [
            (.queued, [.start, .pause, .cancel]), (.paused, [.resume, .cancel]),
            (.connecting, [.pause, .cancel]), (.downloading, [.pause, .cancel]),
            (.retrying, [.pause, .cancel]), (.pausing, [.cancel]), (.verifying, [.pause, .cancel]),
            (.finalizing, []), (.completed, []), (.failed, []), (.cancelled, []), (.unknown(99), [])
        ]
        for (state, expected) in allowed {
            let row = QueueRow(id: id, state: state, destination: nil)
            try check(Set(QueueAction.allCases.filter { $0.allowed(in: row) }) == expected, "action availability")
        }
        let pending = QueueRow(id: id, state: .finalizing, destination: nil, warning: .publicationSyncPending)
        try check(!pending.isActive && pending.matchesIssue != nil, "pending publication")
        try check(QueueNotice.message(.tooLate).contains("already started"), "TooLate explanation")

        let draft = DownloadDraft(url: "https://example.invalid/report?signature=private", filename: "report",
                                  folder: root, expectedLength: "0", expectedDigest: String(repeating: "aB", count: 32))
        let request = try draft.validated()
        try check(request.expectations.length == 0 && request.expectations.sha256 == Data(repeating: 0xab, count: 32),
                  "optional verification inputs")
        try check(DownloadDraft.suggestedName(for: draft.url) == "report", "suggested name contains a query")
        var invalid = draft
        invalid.url = "https://user:secret@example.invalid/file?token=private"
        try rejects(.invalidURL) { _ = try invalid.validated() }
        try check(!QueueNotice.message(AppIssue.invalidURL).contains("secret"), "redaction")
        invalid = draft
        invalid.filename = "../other"
        try rejects(.invalidName) { _ = try invalid.validated() }
        invalid = draft
        invalid.expectedLength = "18446744073709551616"
        try rejects(.invalidLength) { _ = try invalid.validated() }
        invalid = draft
        invalid.expectedDigest = String(repeating: "Z", count: 64)
        try rejects(.invalidDigest) { _ = try invalid.validated() }
        print("App presentation, filtering, action rules, validation and redaction passed")
    }

    private static func refinedPresentation(_ root: URL) throws {
        let url = "https://example.invalid/Design%20%26amp%3B%20Development.zip?name=ignored&amp;token=private"
        let name = DownloadDraft.suggestedName(for: url)
        try check(name == "Design &amp; Development.zip", "URL path entity was rewritten")
        try check(DownloadDraft.suggestedName(for: "https://example.invalid/plain.zip?filename=literal&amp;id=7")
                  == "plain.zip", "URL query supplied a filename")
        try check(DownloadDraft.suggestedName(for: "https://example.invalid/escaped%2526amp%253B.zip")
                  == "escaped%26amp%3B.zip", "URL basename was decoded twice")
        try check(DownloadDraft.suggestedName(for: "https://example.invalid/injected%2Fname.zip").isEmpty,
                  "escaped path separator was accepted as a filename")
        let draft = DownloadDraft(url: url, filename: "Chosen &amp; Kept.zip", folder: root)
        try check(try draft.validated().destination.lastPathComponent == draft.filename,
                  "explicit literal filename did not round-trip")
        try check(DownloadDraft.validatedAddress("  \(url)  ") == url &&
                  DownloadDraft.validatedAddress("file:///tmp/other") == nil &&
                  DownloadDraft.validatedAddress("https://user:secret@example.invalid/") == nil,
                  "drop accepted a disallowed address")

        let first = DownloadIdentifier(rawValue: 11)!
        let second = DownloadIdentifier(rawValue: 19)!
        var active = QueueRow(id: first, state: .downloading, destination: nil, generation: 1,
                              written: 20, total: 100, speed: 420)
        let unknown = QueueRow(id: second, state: .connecting, destination: nil)
        let done = QueueRow(id: second, state: .completed, destination: nil, written: 36, total: 36, speed: 700)
        let paused = QueueRow(id: second, state: .paused, destination: nil)
        try check(active.primaryAction == .pause && paused.primaryAction == .resume &&
                  done.primaryAction == nil && unknown.sizeLabel == nil,
                  "row action or missing metric presentation")
        try check(done.integrityLabel == "File verified before publication", "reported completion verification")
        let activity = TransferActivity(rows: [active, unknown, done])
        try check(activity.activeCount == 2 && activity.measuredCount == 1 && activity.rate == 420 &&
                  TransferActivity(rows: [unknown, done]).rate == nil, "aggregate included unavailable or finished rates")

        let now = Date(timeIntervalSince1970: 100)
        var history = SpeedHistory()
        history.append(unknown, at: now)
        try check(history.samples.isEmpty, "unknown speed became a chart sample")
        history.append(active, at: now)
        active.speed = 615
        history.append(active, at: now.addingTimeInterval(0.2))
        history.append(paused, at: now.addingTimeInterval(0.4))
        active.generation = 2
        history.append(active, at: now.addingTimeInterval(0.6))
        try check(history.samples.map(\.rate) == [420, 615, 615] &&
                  history.samples[0].segment == history.samples[1].segment &&
                  history.samples[1].segment != history.samples[2].segment, "chart synthesized data or joined attempts")
        for tick in 1...200 { history.append(active, at: now.addingTimeInterval(Double(tick))) }
        try check(history.samples.count == 150 && history.samples.last?.id == now.addingTimeInterval(200),
                  "speed window did not remain bounded")

        print("Relay filename, contextual actions, measured activity and bounded chart passed")
    }

    private static func files(_ root: URL) throws {
        let absent = root.appendingPathComponent("missing", isDirectory: true)
        try rejects(.inaccessibleFolder) { try DestinationAccess.checkFolder(absent) }
        let target = root.appendingPathComponent("dangling")
        try FileManager.default.createSymbolicLink(at: target, withDestinationURL: absent)
        let draft = DownloadDraft(url: "http://example.invalid/file", filename: "dangling", folder: root)
        try rejects(.existingDestination) { try DestinationAccess.checkNewDestination(draft.validated()) }

        let store = AppStore(root: root.appendingPathComponent("Preferences", isDirectory: true))
        var settings = try store.load()
        try check(settings == AppSettings(), "unexpected new settings")
        settings.directory = root.path
        settings.retries = 0
        settings.bodySeconds = 8
        settings.startImmediately = false
        try store.save(settings)
        try check(try store.load() == settings, "settings round trip")
        let json = store.root.appendingPathComponent("settings.json")
        let attributes = try FileManager.default.attributesOfItem(atPath: json.path)
        try check((attributes[.posixPermissions] as? NSNumber)?.intValue == 0o600, "settings permissions")
        try FileManager.default.moveItem(at: json, to: json.appendingPathExtension("saved"))
        try FileManager.default.createSymbolicLink(at: json, withDestinationURL: target)
        try rejects(.unreadableSettings) { _ = try store.load() }
        try rejects(.unreadableSettings) { try store.save(settings) }
        print("App destination preflight and private settings passed")
    }

    private static func polling(_ root: URL) async throws {
        let engine = GatedQueue()
        let store = AppStore(root: root.appendingPathComponent("Gated", isDirectory: true))
        let model = AppModel(locateStore: { store }, openEngine: { _, _ in engine })
        try check(await model.open()?.value == true, "open gated model")
        await engine.pollStarted.wait()

        let id = model.rows.first!.id
        let command = model.apply(.pause, to: id)
        // The MainActor is still responsive while the read is suspended. One command owns the slot.
        model.search = "sample"
        try check(model.isBusy && model.visibleRows.count == 1 && model.apply(.cancel, to: id) == nil,
                  "overlapping command or blocked presentation")
        await engine.finishPoll.release()
        try check(await command?.value == true && model.rows.first?.state == .paused, "pause after pending read")
        let before = await engine.observations()
        try await Task.sleep(for: .milliseconds(450))
        let after = await engine.observations()
        try check(before.reads == after.reads && after.peak == 1, "idle polling or overlapping reads")

        let termination = AppTermination()
        let didRequestExit = Latch()
        var finalReply: NSApplication.TerminateReply?
        let initialReply = termination.request(settle: { await model.shutdown() }, terminate: {
            finalReply = termination.request(settle: { false }, terminate: {})
            Task { await didRequestExit.release() }
        })
        try check(initialReply == .terminateCancel, "initial quit must leave AppKit's run loop free")
        await engine.shutdownStarted.wait()
        try check(model.isClosing && model.refresh() == nil && model.apply(.cancel, to: id) == nil,
                  "commands accepted during shutdown")
        let repeatedReply = termination.request(settle: {
            preconditionFailure("duplicate quit started another shutdown")
        }, terminate: {
            preconditionFailure("duplicate quit attempted to terminate")
        })
        try check(repeatedReply == .terminateCancel && finalReply == nil, "quit was permitted during settlement")
        let unloaded = await engine.observations()
        try check(!unloaded.released, "release before shutdown settlement")
        await engine.finishShutdown.release()
        await didRequestExit.wait()
        try check(finalReply == .terminateNow, "AppKit did not get an immediate reply after settlement")
        let closed = await engine.observations()
        try check(closed.released, "settled handle was not released")
        print("App polling lifecycle, MainActor responsiveness and graceful quit bridge passed")
    }

    private static func realModel(_ root: URL) -> AppModel {
        let store = AppStore(root: root.appendingPathComponent("Support", isDirectory: true))
        return AppModel(locateStore: { store })
    }

    private static func queueRestoration(_ root: URL) async throws {
        let model = realModel(root)
        try check(await model.open()?.value == true, "open real app model")
        var settings = model.settings
        settings.startImmediately = false
        settings.directory = root.path
        settings.retries = 0
        try check(await model.save(settings)?.value == true, "save real model settings")

        let url = "https://example.invalid/download?signature=private"
        let draft = DownloadDraft(url: url, filename: "queued payload", folder: root,
                                  expectedLength: "0", startImmediately: false)
        try check(await model.add(draft)?.value == true, "add with explicit expected length")
        let id = model.selection!
        try check(model.selectedRow?.total == 0 && model.selectedRow?.state == .queued, "known zero snapshot")
        try check(await model.apply(.pause)?.value == true, "pause queued job")
        var other = draft
        other.filename = "another payload"
        other.expectedLength = ""
        try check(await model.add(other)?.value == true && model.selectedRow?.total == nil, "per-job length leaked")
        let competing = realModel(root)
        try check(await competing.open()?.value == false &&
                  competing.notice == QueueNotice.message(.alreadyOpen), "exclusive queue ownership")
        try check(await competing.shutdown(), "close failed open")
        try check(await model.shutdown(), "real model shutdown")

        let reopened = realModel(root)
        try check(await reopened.open()?.value == true && reopened.settings == settings, "reopen app settings")
        try check(reopened.rows.first(where: { $0.id == id })?.state == .paused &&
                  reopened.rows.contains(where: { $0.total == nil }), "restore app queue")
        reopened.filter = .paused
        reopened.search = "payload"
        try check(reopened.visibleRows.map(\.id) == [id], "combined search and filter")
        try check(await reopened.apply(.cancel, to: id)?.value == true, "cancel restored job")
        try check(await reopened.shutdown(), "reopened app shutdown")
        print("App production FFI queue, per-download length, ownership and restart passed")
    }

    private static func waitFor(
        _ model: AppModel, _ id: DownloadIdentifier, _ predicate: (QueueRow) -> Bool
    ) async throws -> QueueRow {
        let clock = ContinuousClock()
        let deadline = clock.now + .seconds(12)
        while clock.now < deadline {
            if let row = model.rows.first(where: { $0.id == id }) {
                if predicate(row) { return row }
                if row.state == .failed { throw CheckFailure(description: row.matchesIssue ?? "transfer failed") }
            }
            try await Task.sleep(for: .milliseconds(30))
        }
        throw CheckFailure(description: "timed out waiting for view model snapshot")
    }

    private static func makeDownload(
        _ model: AppModel, _ root: URL, _ address: String, _ filename: String,
        start: Bool = true, digest: String = ""
    ) async throws -> DownloadIdentifier {
        let draft = DownloadDraft(url: address, filename: filename, folder: root,
                                  expectedLength: "8", expectedDigest: digest, startImmediately: start)
        try check(await model.add(draft)?.value == true, model.notice ?? "queue add failed")
        guard let id = model.selection else { throw CheckFailure(description: "missing selection") }
        return id
    }

    private static func network(_ root: URL, base: String) async throws {
        let bytes = Data("fourteen".utf8)
        let hash = SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined()
        let model = realModel(root)
        try check(await model.open()?.value == true, "open network queue")
        let resumed = try await makeDownload(model, root, base + "/resume", "resumed", digest: hash)
        let progress = try await waitFor(model, resumed) { $0.state == .downloading && $0.written == 4 }
        try check(progress.received == 4 && progress.total == 8, "live transfer progress")
        try check(await model.apply(.pause, to: resumed)?.value == true, "active pause")
        try check(model.rows.first { $0.id == resumed }?.durable == 4, "durable pause")
        try check(await model.shutdown(), "shutdown paused run")

        let reopened = realModel(root)
        try check(await reopened.open()?.value == true, "reopen paused run")
        try check(reopened.rows.first { $0.id == resumed }?.state == .paused, "reopen initiated network work")
        try check(await reopened.apply(.resume, to: resumed)?.value == true, "resume")
        let completed = try await waitFor(reopened, resumed) { $0.state == .completed }
        try check(completed.inherited == 4 && completed.durable == 8, "resumed byte accounting")
        try check(try Data(contentsOf: root.appendingPathComponent("resumed")) == bytes, "exact publication")

        let cancelled = try await makeDownload(reopened, root, base + "/cancel", "cancelled")
        _ = try await waitFor(reopened, cancelled) { $0.state == .downloading && $0.written == 4 }
        try check(await reopened.apply(.cancel, to: cancelled)?.value == true, "active cancel")
        try check(reopened.rows.first { $0.id == cancelled }?.state == .cancelled &&
                  !FileManager.default.fileExists(atPath: root.appendingPathComponent("cancelled").path),
                  "cancelled output")

        let retry = try await makeDownload(reopened, root, base + "/retry", "retried")
        _ = try await waitFor(reopened, retry) { $0.state == .retrying && $0.retryAtMilliseconds != nil }
        let retried = try await waitFor(reopened, retry) { $0.state == .completed }
        try check(retried.retryCount == 1 && (try Data(contentsOf: root.appendingPathComponent("retried"))) == bytes,
                  "retry did not publish exact output")

        let bad = try await makeDownload(reopened, root, base + "/digest", "wrong-digest",
                                         digest: String(repeating: "0", count: 64))
        _ = try await waitFor(reopened, bad) { $0.state == .failed && $0.error == .integrity }
        try check(!FileManager.default.fileExists(atPath: root.appendingPathComponent("wrong-digest").path),
                  "digest mismatch was published")

        let existing = try await makeDownload(reopened, root, base + "/existing", "conflict", start: false)
        let original = Data("unrelated".utf8)
        try original.write(to: root.appendingPathComponent("conflict"))
        try check(await reopened.apply(.start, to: existing)?.value == true, "start late-conflict fixture")
        _ = try await waitFor(reopened, existing) { $0.state == .failed && $0.error == .destinationConflict }
        try check(try Data(contentsOf: root.appendingPathComponent("conflict")) == original, "overwrote unrelated file")

        let running = try await makeDownload(reopened, root, base + "/graceful", "graceful")
        _ = try await waitFor(reopened, running) { $0.state == .downloading && $0.written == 4 }
        try check(await reopened.shutdown(), "quit during active transfer")
        let reopenedAgain = realModel(root)
        try check(await reopenedAgain.open()?.value == true, "reopen after active quit")
        try check(reopenedAgain.rows.first { $0.id == running }?.state == .paused &&
                  reopenedAgain.rows.first { $0.id == running }?.durable == 4, "active shutdown checkpoint")
        try check(await reopenedAgain.shutdown(), "close final instance")
        print("App production transfer, retry, pause/resume, cancel, exact files and graceful quit passed")
    }

    private static func interrupt(_ root: URL, base: String) async throws {
        let model = realModel(root)
        try check(await model.open()?.value == true, "open interrupt fixture")
        let id = try await makeDownload(model, root, base + "/interrupted", "interrupted")
        _ = try await waitFor(model, id) { $0.durable == 4 }
        FileHandle.standardOutput.write(Data("interruption-checkpoint\n".utf8))
        try await Task.sleep(for: .seconds(30))
        throw CheckFailure(description: "interruption fixture was not killed")
    }

    private static func restoreInterrupted(_ root: URL) async throws {
        let model = realModel(root)
        try check(await model.open()?.value == true, "reopen after process kill")
        try check(model.rows.count == 1 && model.rows[0].state == .paused &&
                  model.rows[0].durable == 4 &&
                  !FileManager.default.fileExists(atPath: root.appendingPathComponent("interrupted").path),
                  "interrupted process did not restore the paused prefix")
        try check(await model.shutdown(), "close restored interrupt fixture")
        print("App restart after process termination passed")
    }
}
