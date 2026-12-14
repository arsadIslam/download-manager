import Foundation
import ManagedDownloadClient

enum QueueFilter: String, CaseIterable, Identifiable {
    case all = "All Downloads"
    case active = "Active"
    case paused = "Paused"
    case completed = "Completed"
    case failed = "Failed"
    case cancelled = "Cancelled"

    var id: Self { self }

    var label: String { self == .all ? "All" : rawValue }

    func includes(_ row: QueueRow) -> Bool {
        switch self {
        case .all: true
        case .active: row.isActive
        case .paused: row.state == .paused
        case .completed: row.state == .completed
        case .failed: row.state == .failed
        case .cancelled: row.state == .cancelled
        }
    }
}

enum QueueAction: String, CaseIterable, Identifiable, Sendable {
    case start = "Start"
    case pause = "Pause"
    case resume = "Resume"
    case cancel = "Cancel"

    var id: Self { self }

    var icon: String {
        switch self {
        case .start: "arrow.down.circle"
        case .pause: "pause.circle"
        case .resume: "play.circle"
        case .cancel: "xmark.circle"
        }
    }

    func allowed(in row: QueueRow) -> Bool {
        switch (self, row.state) {
        case (.start, .queued): true
        case (.pause, .queued), (.pause, .connecting), (.pause, .downloading), (.pause, .retrying),
             (.pause, .verifying): true
        case (.resume, .paused): !row.retryDeadlineUnknown && row.retryAtMilliseconds != Int64.max
        case (.cancel, .queued), (.cancel, .paused), (.cancel, .connecting),
             (.cancel, .downloading), (.cancel, .pausing), (.cancel, .retrying), (.cancel, .verifying): true
        default: false
        }
    }
}

struct QueueRow: Identifiable, Equatable, Sendable {
    let id: DownloadIdentifier
    let state: DownloadState
    let destination: String?
    var generation: Int64 = 0
    var received: UInt64 = 0
    var written: UInt64 = 0
    var durable: UInt64 = 0
    var inherited: UInt64 = 0
    var total: UInt64?
    var speed: Double?
    var etaMilliseconds: UInt64?
    var retryCount: UInt32 = 0
    var retryAtMilliseconds: Int64?
    var retryDeadlineUnknown = false
    var error: DownloadErrorCategory?
    var warning: DownloadErrorCategory?

    var filename: String {
        destination.map { URL(fileURLWithPath: $0).lastPathComponent } ?? "Filename unavailable"
    }

    var isActive: Bool {
        switch state {
        case .connecting, .downloading, .pausing, .retrying, .verifying: true
        case .finalizing: warning != .publicationSyncPending
        default: false
        }
    }

    var fraction: Double? {
        guard let total else { return nil }
        guard total > 0 else { return state == .completed ? 1 : 0 }
        return Double(min(total, written)) / Double(total)
    }

    var primaryAction: QueueAction? {
        [.start, .resume, .pause].first { action in
            (action != .pause || isActive) && action.allowed(in: self)
        }
    }

    var sizeLabel: String? {
        if let total {
            return state == .completed ? displayBytes(written) : "\(displayBytes(written)) of \(displayBytes(total))"
        }
        return written > 0 || state == .completed ? displayBytes(written) : nil
    }

    var measuredRate: Double? {
        guard let speed, speed.isFinite, speed >= 0, speed < Double(UInt64.max) else { return nil }
        return speed
    }

    var integrityLabel: String {
        switch state {
        case .completed: "File verified before publication"
        case .verifying: "Checking file integrity"
        case .finalizing: "File verified, finalization pending"
        case .failed where error == .integrity: "Verification failed"
        case .cancelled, .failed: "No completed verification reported"
        default: "Pending"
        }
    }

    var matchesIssue: String? { warning.map(QueueNotice.message) ?? error.map(QueueNotice.message) }

    func matches(_ text: String) -> Bool {
        text.isEmpty || filename.localizedStandardContains(text)
            || destination?.localizedStandardContains(text) == true
    }

    var speedLabel: String? {
        measuredRate.map(displayRate)
    }

    var etaLabel: String? {
        guard let etaMilliseconds, let value = Int64(exactly: etaMilliseconds) else { return nil }
        return Duration.milliseconds(value).formatted(.units(allowed: [.hours, .minutes, .seconds], width: .abbreviated))
    }

    var retryLabel: String? {
        if retryDeadlineUnknown { return "Retry deadline unavailable" }
        guard let time = retryAtMilliseconds else { return retryCount == 0 ? nil : "Retries used: \(retryCount)" }
        if time == Int64.max { return "Server requested a delay outside the retry window" }
        let date = Date(timeIntervalSince1970: Double(time) / 1_000)
        return "Retry eligible at \(date.formatted(date: .abbreviated, time: .standard))"
    }
}

extension QueueRow {
    init(snapshot: DownloadSnapshot) {
        self.init(
            id: snapshot.id, state: snapshot.state, destination: snapshot.destination,
            generation: snapshot.generation, received: snapshot.receivedBytes, written: snapshot.writtenBytes, durable: snapshot.durableBytes,
            inherited: snapshot.initialDurableBytes, total: snapshot.expectedLength,
            speed: snapshot.bytesPerSecond, etaMilliseconds: snapshot.etaMilliseconds,
            retryCount: snapshot.retryCount, retryAtMilliseconds: snapshot.retryAtMilliseconds,
            retryDeadlineUnknown: snapshot.retryDeadlineUnknown,
            error: snapshot.error, warning: snapshot.publicationWarning
        )
    }
}

extension DownloadState {
    var label: String {
        switch self {
        case .queued: "Queued"
        case .connecting: "Connecting"
        case .downloading: "Downloading"
        case .pausing: "Pausing"
        case .paused: "Paused"
        case .retrying: "Waiting to retry"
        case .verifying: "Verifying"
        case .finalizing: "Finalizing"
        case .completed: "Completed"
        case .failed: "Failed"
        case .cancelled: "Cancelled"
        case .unknown: "Unknown"
        }
    }
}

func displayBytes(_ value: UInt64) -> String {
    value.formatted(.byteCount(style: .file, spellsOutZero: false))
}

func displayRate(_ rate: Double) -> String {
    "\(displayBytes(UInt64(rate.rounded(.down))))/s"
}

struct TransferActivity {
    let activeCount: Int
    let measuredCount: Int
    let rate: Double?

    init(rows: [QueueRow]) {
        let active = rows.filter(\.isActive)
        activeCount = active.count
        let rates = active.compactMap(\.measuredRate)
        measuredCount = rates.count
        let sum = rates.reduce(0, +)
        rate = !rates.isEmpty && sum < Double(UInt64.max) ? sum : nil
    }
}

struct SpeedHistory {
    struct Sample: Identifiable {
        let id: Date
        let rate: Double
        let segment: Int
    }

    private(set) var samples: [Sample] = []
    private var previousGeneration: Int64?
    private var segment = 0

    mutating func append(_ row: QueueRow, at time: Date) {
        guard row.isActive, let rate = row.measuredRate else {
            previousGeneration = nil
            return
        }
        if let last = samples.last, time <= last.id { return }
        if previousGeneration != row.generation { segment += 1 }
        previousGeneration = row.generation
        samples.append(Sample(id: time, rate: rate, segment: segment))
        if samples.count > 150 { samples.removeFirst(samples.count - 150) }
    }
}

enum QueueNotice {
    static func message(_ error: any Error) -> String {
        if let error = error as? ManagedDownloadError { return message(error.category) }
        if let issue = error as? AppIssue {
            switch issue {
            case .invalidURL: return "Enter an HTTP or HTTPS address without embedded credentials."
            case .invalidName: return "Enter a filename with no slashes or control characters."
            case .invalidLength: return "Enter a whole number of bytes."
            case .invalidDigest: return "Enter a trusted SHA-256 digest with 64 hexadecimal characters."
            case .selectFolder: return "Choose a destination folder."
            case .inaccessibleFolder: return "The destination folder is missing or cannot be written."
            case .existingDestination: return "An item already exists with that filename. Choose another name."
            case .privateStorage: return "Relay could not use its private application support folder."
            case .unreadableSettings: return "Relay could not read its settings. The settings file was preserved."
            case .invalidSettings: return "Enter whole retry counts and positive timeout values."
            }
        }
        return "Relay could not complete the operation."
    }

    static func message(_ category: DownloadErrorCategory) -> String {
        switch category {
        case .tooLate: "Publication has already started. The download could no longer be cancelled."
        case .alreadyOpen: "Another Relay instance is using this queue. Close it, then open the queue again."
        case .privateStore: "The queue requires private local storage."
        case .unsupportedSchema: "This queue was created with an unsupported database version."
        case .database: "The queue database could not complete the operation."
        case .invalidState, .staleAttempt: "The download state changed. Review its current status."
        case .destinationClaimed: "Another download is using this destination."
        case .destinationConflict: "The destination already exists. Relay preserved it."
        case .retryDeferred: "The server requested a delay. Resume when the retry deadline is closer."
        case .retryDeadlineUnknown: "The previous retry deadline could not be verified."
        case .configuration, .invalidArgument, .invalidUTF8: "Relay could not use one of the supplied values."
        case .http: "The server response did not meet the download requirements."
        case .timeout: "The connection or transfer timed out."
        case .network: "The download was interrupted by a network error."
        case .integrity: "The downloaded data failed verification."
        case .capacity: "The download exceeds the configured size or staging limit."
        case .storage: "Relay could not access or write the destination storage."
        case .stagingChanged: "The saved partial file could not be verified. Recovery files were preserved."
        case .representationChanged: "The remote file changed during transfer."
        case .publicationUncertain: "Relay could not confirm publication. Candidate files were preserved."
        case .publicationSyncPending: "Publication synchronization is pending. Reopen Relay to reconcile it."
        case .publicationCleanupUncertain: "The output was committed. Relay preserved files it could not safely clean up."
        case .closed: "The queue is closed."
        case .unknownDownload: "This download is no longer available."
        default: "Relay could not complete the operation."
        }
    }
}
