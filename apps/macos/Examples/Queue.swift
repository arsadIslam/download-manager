import Foundation
import ManagedDownloadClient

private enum ConsumerFailure: Error {
    case assertion(String)
}

private func require(_ condition: Bool, _ message: String) throws {
    guard condition else { throw ConsumerFailure.assertion(message) }
}

@main
@MainActor
struct QueueExample {
    static func main() async throws {
        let arguments = CommandLine.arguments
        try require(arguments.count == 3 || arguments.count == 5,
                    "usage: queue STORE DESTINATION [RESUME_URL CANCEL_URL]")
        let store = arguments[1]
        let destination = arguments[2]
        if arguments.count == 3 {
            try await persistentQueue(store, destination)
        } else {
            try await transfer(store, destination, arguments[3], arguments[4])
        }
    }

    private static func persistentQueue(_ store: String, _ destination: String) async throws {
        let config = try await ManagedDownloads.defaultConfiguration()
        try require(config.checkpointIntervalMilliseconds > 0, "Swift default configuration")
        var manager = try await ManagedDownloads.open(queuePath: store, configuration: config)
        let id = try await manager.add(url: "https://example.invalid/queued?token=fixture",
                                       destination: destination)
        let queued = try await manager.snapshot(id)
        try require(queued.state == .queued && queued.destination == destination, "Swift queued snapshot")
        try require(queued.expectedLength == nil && queued.etaMilliseconds == nil &&
                    queued.bytesPerSecond == nil && queued.retryAtMilliseconds == nil, "unknown values")
        try require(!String(reflecting: queued).contains(destination), "snapshot diagnostics expose destination")
        for try await view in manager.progress(for: id) {
            try require(view == queued, "polling should see the queued snapshot")
        }

        do {
            _ = try await manager.add(url: "file://user:secret@example.invalid/?token=secret",
                                      destination: destination)
            throw ConsumerFailure.assertion("unsupported URL was accepted")
        } catch let error as ManagedDownloadError {
            try require(error.category == .configuration &&
                        !String(reflecting: error).contains("secret"), "redacted error category")
        }

        try await manager.pause(id)
        try await manager.shutdown()
        try await manager.shutdown()
        try await manager.release()
        try await manager.release()
        do {
            _ = try await manager.snapshot(id)
            throw ConsumerFailure.assertion("released manager was usable")
        } catch let error as ManagedDownloadError {
            try require(error.category == .closed, "Swift release")
        }

        var configured = config
        configured.trustedLength = 0
        configured.trustedSHA256 = Data(repeating: 0, count: 31)
        do {
            _ = try await ManagedDownloads.open(queuePath: store, configuration: configured)
            throw ConsumerFailure.assertion("invalid configured digest was accepted")
        } catch let error as ManagedDownloadError {
            try require(error.category == .configuration, "invalid digest category")
        }
        configured.trustedSHA256 = nil
        manager = try await ManagedDownloads.open(queuePath: store, configuration: configured)
        let rows = try await manager.list()
        try require(rows.count == 1 && rows[0].id == id && rows[0].state == .paused, "reopened queue")
        try await manager.cancel(id)
        let cancelled = try await manager.snapshot(id)
        try require(cancelled.state == .cancelled, "durable cancellation")
        let zero = try await manager.add(url: "https://example.invalid/empty", destination: destination + ".zero")
        let entries = try await manager.list()
        try require(entries.count == 2 && entries[0].id == id && entries[0].destination == destination &&
                    entries[1].id == zero && entries[1].expectedLength == 0 &&
                    entries[1].destination == destination + ".zero", "known zero and multiple path ranges")
        try await manager.shutdown()
        try await manager.release()
        print("Swift runtime, polling, persistence and typed snapshots passed")
    }

    private static func waitFor(
        _ manager: ManagedDownloads, _ id: DownloadIdentifier, _ state: DownloadState, _ written: UInt64
    ) async throws -> DownloadSnapshot {
        let clock = ContinuousClock()
        let deadline = clock.now + .seconds(8)
        for try await snapshot in manager.progress(for: id) {
            if snapshot.state == state && snapshot.writtenBytes >= written {
                return snapshot
            }
            if clock.now >= deadline { break }
        }
        throw ConsumerFailure.assertion("Swift fixture did not reach the expected state")
    }

    private static func transfer(
        _ store: String, _ destination: String, _ resumeURL: String, _ cancelURL: String
    ) async throws {
        var config = try await ManagedDownloads.defaultConfiguration()
        config.checkpointBytes = 1
        config.maxRetries = 0
        var manager = try await ManagedDownloads.open(queuePath: store, configuration: config)
        let id = try await manager.add(url: resumeURL, destination: destination)
        try await manager.start(id)
        let writing = try await waitFor(manager, id, .downloading, 4)
        try require(writing.receivedBytes == 4 && writing.expectedLength == 8, "Swift progress")
        try await manager.pause(id)
        let paused = try await manager.snapshot(id)
        try require(paused.state == .paused && paused.durableBytes == 4, "Swift pause checkpoint")
        try await manager.shutdown()
        try await manager.release()

        manager = try await ManagedDownloads.open(queuePath: store, configuration: config)
        let restored = try await manager.list()
        try require(restored.count == 1 && restored[0].id == id &&
                    restored[0].durableBytes == 4, "Swift resumed checkpoint")
        try await manager.resume(id)
        let complete = try await waitFor(manager, id, .completed, 8)
        try require(complete.initialDurableBytes == 4 && complete.newlyReceivedBytes == 4, "resumed progress")
        let output = try Data(contentsOf: URL(fileURLWithPath: destination))
        try require(output == Data("fourteen".utf8), "exact published bytes")
        do {
            try await manager.cancel(id)
            throw ConsumerFailure.assertion("publication accepted late cancellation")
        } catch let error as ManagedDownloadError {
            try require(error.category == .tooLate, "Swift TooLate propagation")
        }

        let cancelPath = destination + ".cancelled"
        let other = try await manager.add(url: cancelURL, destination: cancelPath)
        try await manager.start(other)
        _ = try await waitFor(manager, other, .downloading, 4)
        try await manager.cancel(other)
        let cancelled = try await manager.snapshot(other)
        try require(cancelled.state == .cancelled && !FileManager.default.fileExists(atPath: cancelPath),
                    "Swift active cancel")
        try await manager.shutdown()
        try await manager.release()
        print("Swift managed transfer, pause/resume, cancellation and TooLate passed")
    }
}
