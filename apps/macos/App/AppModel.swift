import Foundation
import ManagedDownloadClient
import Observation

protocol QueueConnection: Sendable {
    func rows() async throws -> [QueueRow]
    func add(_ request: DownloadRequest) async throws -> DownloadIdentifier
    func apply(_ action: QueueAction, to id: DownloadIdentifier) async throws
    func shutdown() async throws
    func release() async throws
}

struct RustQueue: QueueConnection {
    let manager: ManagedDownloads

    func rows() async throws -> [QueueRow] {
        try await manager.list().map(QueueRow.init(snapshot:))
    }

    func add(_ request: DownloadRequest) async throws -> DownloadIdentifier {
        try await manager.add(url: request.address, destination: request.destination.path,
                              expectations: request.expectations)
    }

    func apply(_ action: QueueAction, to id: DownloadIdentifier) async throws {
        switch action {
        case .start: try await manager.start(id)
        case .pause: try await manager.pause(id)
        case .resume: try await manager.resume(id)
        case .cancel: try await manager.cancel(id)
        }
    }

    func shutdown() async throws { try await manager.shutdown() }
    func release() async throws { try await manager.release() }
}

@MainActor
@Observable
final class AppModel {
    private(set) var rows: [QueueRow] = []
    private(set) var settings = AppSettings()
    private(set) var defaults: ManagerConfiguration?
    private(set) var isReady = false
    private(set) var isBusy = false
    private(set) var isClosing = false
    var notice: String?
    var selection: DownloadIdentifier?
    var filter: QueueFilter = .all
    var search = ""
    var showingAdd = false
    private(set) var addAddress = ""
    private(set) var inspectedID: DownloadIdentifier?
    private(set) var speedHistory = SpeedHistory()

    @ObservationIgnored private let locateStore: @Sendable () throws -> AppStore
    @ObservationIgnored private let openEngine: @Sendable (String, ManagerConfiguration) async throws -> any QueueConnection
    @ObservationIgnored private var connection: (any QueueConnection)?
    @ObservationIgnored private var store: AppStore?
    @ObservationIgnored private var polling: Task<Void, Never>?
    @ObservationIgnored private var command: Task<Bool, Never>?
    @ObservationIgnored private var closing: Task<Bool, Never>?

    init(
        locateStore: @escaping @Sendable () throws -> AppStore = { try AppStore.userStore() },
        openEngine: @escaping @Sendable (String, ManagerConfiguration) async throws -> any QueueConnection = {
            RustQueue(manager: try await ManagedDownloads.open(queuePath: $0, configuration: $1))
        }
    ) {
        self.locateStore = locateStore
        self.openEngine = openEngine
    }

    var visibleRows: [QueueRow] {
        let query = search.trimmingCharacters(in: .whitespacesAndNewlines)
        return rows.filter { filter.includes($0) && $0.matches(query) }
    }

    var selectedRow: QueueRow? { visibleRows.first { $0.id == selection } }
    var activeCount: Int { rows.count(where: \.isActive) }
    var inspectedRow: QueueRow? { rows.first { $0.id == inspectedID } }

    func presentAdd(address: String = "") {
        guard canSubmit, !showingAdd, inspectedID == nil else { return }
        guard address.isEmpty || DownloadDraft.validatedAddress(address) != nil else {
            notice = QueueNotice.message(AppIssue.invalidURL)
            return
        }
        addAddress = address
        showingAdd = true
    }

    func clearAddAddress() { addAddress = "" }

    func inspect(_ id: DownloadIdentifier?) {
        guard id != inspectedID else { return }
        if let id, showingAdd || isClosing || !rows.contains(where: { $0.id == id }) { return }
        inspectedID = id
        speedHistory = SpeedHistory()
        if let inspectedRow { speedHistory.append(inspectedRow, at: .now) }
    }

    private func publishRows(_ latest: [QueueRow]) {
        rows = latest
        if let inspectedRow { speedHistory.append(inspectedRow, at: .now) }
    }
    var canSubmit: Bool { isReady && !isBusy && !isClosing }

    @discardableResult
    func open() -> Task<Bool, Never>? {
        guard !isReady else { return nil }
        return submit {
            let load = self.locateStore
            let (store, settings) = try await Task.detached(priority: .utility) {
                let store = try load()
                return (store, try store.load())
            }.value
            let defaults = try await ManagedDownloads.defaultConfiguration()
            let config = try settings.applying(to: defaults)
            let engine = try await self.openEngine(store.queuePath, config)
            self.store = store
            self.defaults = defaults
            self.settings = settings
            self.connection = engine
            self.isReady = true
        }
    }

    func allowed(_ action: QueueAction, row: QueueRow?) -> Bool {
        canSubmit && row.map(action.allowed(in:)) == true
    }

    @discardableResult
    func apply(_ action: QueueAction, to id: DownloadIdentifier? = nil) -> Task<Bool, Never>? {
        let row = id.flatMap { id in rows.first { $0.id == id } } ?? (id == nil ? selectedRow : nil)
        guard let row, allowed(action, row: row), let connection else { return nil }
        return submit { try await connection.apply(action, to: row.id) }
    }

    @discardableResult
    func add(_ draft: DownloadDraft) -> Task<Bool, Never>? {
        guard canSubmit, let connection else { return nil }
        return submit {
            let request = try draft.validated()
            try await Task.detached(priority: .utility) { try DestinationAccess.checkNewDestination(request) }.value
            if self.isClosing { throw CancellationError() }
            let id = try await connection.add(request)
            self.filter = .all
            self.search = ""
            self.selection = id
            if request.startImmediately, !self.isClosing {
                do { try await connection.apply(.start, to: id) }
                catch { self.notice = "The download was queued. " + QueueNotice.message(error) }
            }
        }
    }

    @discardableResult
    func refresh() -> Task<Bool, Never>? {
        guard canSubmit else { return nil }
        return submit {}
    }

    @discardableResult
    func save(_ settings: AppSettings) -> Task<Bool, Never>? {
        guard canSubmit, let store, let defaults else { return nil }
        let directoryChanged = settings.directory != self.settings.directory
        return submit(readAfter: false) {
            _ = try settings.applying(to: defaults)
            try await Task.detached(priority: .utility) {
                if directoryChanged, let directory = settings.directory {
                    try DestinationAccess.checkFolder(URL(fileURLWithPath: directory, isDirectory: true))
                }
                try store.save(settings)
            }.value
            self.settings = settings
        }
    }

    private func submit(
        readAfter: Bool = true, _ operation: @escaping @MainActor () async throws -> Void
    ) -> Task<Bool, Never>? {
        guard command == nil, !isClosing else { return nil }
        isBusy = true
        notice = nil
        let previousPoll = polling
        previousPoll?.cancel()
        let task = Task {
            await previousPoll?.value
            defer {
                command = nil
                isBusy = false
                schedulePoll()
            }
            guard !isClosing else { return false }
            let committed: Bool
            do {
                try await operation()
                committed = true
            } catch {
                if !isClosing { notice = QueueNotice.message(error) }
                committed = false
            }
            if readAfter, !isClosing, let connection {
                do { publishRows(try await connection.rows()) }
                catch { if notice == nil { notice = QueueNotice.message(error) } }
            }
            return committed
        }
        command = task
        return task
    }

    private func schedulePoll() {
        guard polling == nil, command == nil, !isClosing, activeCount > 0, let connection else { return }
        polling = Task { [weak self] in
            defer { self?.polling = nil }
            do {
                while !Task.isCancelled {
                    try await Task.sleep(for: .milliseconds(200))
                    let latest = try await connection.rows()
                    guard !Task.isCancelled, let self, !self.isClosing else { return }
                    self.publishRows(latest)
                    if self.activeCount == 0 { return }
                }
            } catch is CancellationError {
                return
            } catch {
                if !Task.isCancelled { self?.notice = QueueNotice.message(error) }
            }
        }
    }

    func shutdown() async -> Bool {
        if let closing { return await closing.value }
        isClosing = true
        showingAdd = false
        inspect(nil)
        polling?.cancel()
        let read = polling
        let write = command
        let task = Task {
            await read?.value
            _ = await write?.value
            guard let connection else { return true }
            do {
                try await connection.shutdown()
            } catch let error as ManagedDownloadError where error.category == .database {
                // A shutdown reply of Database is sent after worker settlement and SQLite close.
                notice = QueueNotice.message(error)
            } catch {
                notice = "Relay could not confirm that the queue closed. " + QueueNotice.message(error)
                return false
            }
            do {
                try await connection.release()
                self.connection = nil
                isReady = false
                return true
            } catch {
                notice = QueueNotice.message(error)
                return false
            }
        }
        closing = task
        let settled = await task.value
        if !settled {
            closing = nil
            isClosing = false
        }
        return settled
    }
}
