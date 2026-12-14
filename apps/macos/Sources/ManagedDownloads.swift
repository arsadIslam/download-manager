import Dispatch
import DownloadManagerFFI
import Foundation

public struct DownloadIdentifier: Sendable, Hashable {
    public let rawValue: Int64

    public init?(rawValue: Int64) {
        guard rawValue > 0 else { return nil }
        self.rawValue = rawValue
    }
}

public enum DownloadState: Sendable, Equatable {
    case queued, connecting, downloading, pausing, paused, retrying, verifying, finalizing
    case completed, failed, cancelled
    case unknown(UInt32)

    fileprivate init(native value: UInt32) {
        switch value {
        case UInt32(DM_QUEUED): self = .queued
        case UInt32(DM_CONNECTING): self = .connecting
        case UInt32(DM_DOWNLOADING): self = .downloading
        case UInt32(DM_PAUSING): self = .pausing
        case UInt32(DM_PAUSED): self = .paused
        case UInt32(DM_RETRYING): self = .retrying
        case UInt32(DM_VERIFYING): self = .verifying
        case UInt32(DM_FINALIZING): self = .finalizing
        case UInt32(DM_COMPLETED): self = .completed
        case UInt32(DM_FAILED): self = .failed
        case UInt32(DM_CANCELLED): self = .cancelled
        default: self = .unknown(value)
        }
    }
}

public enum DownloadErrorCategory: Sendable, Equatable {
    case invalidArgument, invalidUTF8, invalidHandle, bufferTooSmall, incompatibleABI, panic, internalError
    case closed, alreadyOpen, privateStore, unsupportedSchema, database, unknownDownload, invalidState
    case destinationClaimed, retryDeferred, retryDeadlineUnknown, tooLate, staleAttempt, capacity, worker
    case configuration, http, timeout, network, integrity, destinationConflict, publicationUncertain, storage
    case stagingChanged, representationChanged, publicationSyncPending, publicationCleanupUncertain
    case unknown(UInt32)

    fileprivate init(native value: UInt32) {
        switch value {
        case UInt32(DM_INVALID_ARGUMENT): self = .invalidArgument
        case UInt32(DM_INVALID_UTF8): self = .invalidUTF8
        case UInt32(DM_INVALID_HANDLE): self = .invalidHandle
        case UInt32(DM_BUFFER_TOO_SMALL): self = .bufferTooSmall
        case UInt32(DM_INCOMPATIBLE_ABI): self = .incompatibleABI
        case UInt32(DM_PANIC): self = .panic
        case UInt32(DM_INTERNAL): self = .internalError
        case UInt32(DM_CLOSED): self = .closed
        case UInt32(DM_ALREADY_OPEN): self = .alreadyOpen
        case UInt32(DM_PRIVATE_STORE): self = .privateStore
        case UInt32(DM_SCHEMA_VERSION): self = .unsupportedSchema
        case UInt32(DM_DATABASE): self = .database
        case UInt32(DM_UNKNOWN_DOWNLOAD): self = .unknownDownload
        case UInt32(DM_INVALID_STATE): self = .invalidState
        case UInt32(DM_DESTINATION_CLAIMED): self = .destinationClaimed
        case UInt32(DM_RETRY_DEFERRED): self = .retryDeferred
        case UInt32(DM_RETRY_DEADLINE_UNKNOWN): self = .retryDeadlineUnknown
        case UInt32(DM_TOO_LATE): self = .tooLate
        case UInt32(DM_STALE_ATTEMPT): self = .staleAttempt
        case UInt32(DM_CAPACITY): self = .capacity
        case UInt32(DM_WORKER): self = .worker
        case UInt32(DM_CONFIGURATION): self = .configuration
        case UInt32(DM_HTTP): self = .http
        case UInt32(DM_TIMEOUT): self = .timeout
        case UInt32(DM_NETWORK): self = .network
        case UInt32(DM_INTEGRITY): self = .integrity
        case UInt32(DM_DESTINATION_CONFLICT): self = .destinationConflict
        case UInt32(DM_PUBLICATION_UNCERTAIN): self = .publicationUncertain
        case UInt32(DM_STORAGE): self = .storage
        case UInt32(DM_STAGING_CHANGED): self = .stagingChanged
        case UInt32(DM_REPRESENTATION_CHANGED): self = .representationChanged
        case UInt32(DM_PUBLICATION_SYNC_PENDING): self = .publicationSyncPending
        case UInt32(DM_PUBLICATION_CLEANUP_UNCERTAIN): self = .publicationCleanupUncertain
        default: self = .unknown(value)
        }
    }
}

public struct ManagedDownloadError: Error, Sendable, Equatable {
    public let category: DownloadErrorCategory

    fileprivate init(_ category: DownloadErrorCategory) {
        self.category = category
    }

    fileprivate static func check(_ status: UInt32) throws {
        guard status == UInt32(DM_OK) else { throw Self(.init(native: status)) }
    }
}

public struct ManagerConfiguration: Sendable {
    public var maxBytes: UInt64
    public var maxStagingBytes: UInt64
    public var checkpointBytes: UInt64
    public var checkpointIntervalMilliseconds: UInt64
    public var connectTimeoutMilliseconds: UInt64
    public var headerTimeoutMilliseconds: UInt64
    public var bodyTimeoutMilliseconds: UInt64
    public var retryBaseMilliseconds: UInt64
    public var retryMaxMilliseconds: UInt64
    public var maxRedirects: UInt32
    public var maxRetries: UInt32
    public var trustedLength: UInt64?
    public var trustedSHA256: Data?
    public var trustedRootPEM: Data?

    fileprivate init(_ value: dm_config_v1) {
        maxBytes = value.max_bytes
        maxStagingBytes = value.max_staging_bytes
        checkpointBytes = value.checkpoint_bytes
        checkpointIntervalMilliseconds = value.checkpoint_interval_ms
        connectTimeoutMilliseconds = value.connect_timeout_ms
        headerTimeoutMilliseconds = value.header_timeout_ms
        bodyTimeoutMilliseconds = value.no_progress_timeout_ms
        retryBaseMilliseconds = value.retry_base_ms
        retryMaxMilliseconds = value.retry_max_ms
        maxRedirects = value.max_redirects
        maxRetries = value.max_retries
    }

    fileprivate func native() throws -> dm_config_v1 {
        var value = dm_config_v1()
        value.size = UInt32(MemoryLayout<dm_config_v1>.size)
        value.max_bytes = maxBytes
        value.max_staging_bytes = maxStagingBytes
        value.checkpoint_bytes = checkpointBytes
        value.checkpoint_interval_ms = checkpointIntervalMilliseconds
        value.connect_timeout_ms = connectTimeoutMilliseconds
        value.header_timeout_ms = headerTimeoutMilliseconds
        value.no_progress_timeout_ms = bodyTimeoutMilliseconds
        value.retry_base_ms = retryBaseMilliseconds
        value.retry_max_ms = retryMaxMilliseconds
        value.max_redirects = maxRedirects
        value.max_retries = maxRetries
        if let trustedLength {
            value.flags |= UInt32(DM_CONFIG_TRUSTED_LENGTH)
            value.trusted_length = trustedLength
        }
        if let trustedSHA256 {
            guard trustedSHA256.count == MemoryLayout.size(ofValue: value.trusted_sha256) else {
                throw ManagedDownloadError(.configuration)
            }
            withUnsafeMutableBytes(of: &value.trusted_sha256) { bytes in
                _ = trustedSHA256.copyBytes(to: bytes)
            }
            value.flags |= UInt32(DM_CONFIG_TRUSTED_SHA256)
        }
        return value
    }
}

public struct DownloadExpectations: Sendable {
    public var length: UInt64?
    public var sha256: Data?

    public init(length: UInt64? = nil, sha256: Data? = nil) {
        self.length = length
        self.sha256 = sha256
    }

    fileprivate func native() throws -> dm_expectations_v1 {
        var value = dm_expectations_v1()
        value.size = UInt32(MemoryLayout<dm_expectations_v1>.size)
        if let length {
            value.flags |= UInt32(DM_CONFIG_TRUSTED_LENGTH)
            value.trusted_length = length
        }
        if let sha256 {
            guard sha256.count == MemoryLayout.size(ofValue: value.trusted_sha256) else {
                throw ManagedDownloadError(.configuration)
            }
            withUnsafeMutableBytes(of: &value.trusted_sha256) { _ = sha256.copyBytes(to: $0) }
            value.flags |= UInt32(DM_CONFIG_TRUSTED_SHA256)
        }
        return value
    }
}

public struct DownloadSnapshot: Sendable, Equatable, CustomStringConvertible {
    public let id: DownloadIdentifier
    public let generation: Int64
    public let state: DownloadState
    public let receivedBytes: UInt64
    public let writtenBytes: UInt64
    public let durableBytes: UInt64
    public let initialDurableBytes: UInt64
    public let newlyReceivedBytes: UInt64
    public let expectedLength: UInt64?
    public let bytesPerSecond: Double?
    public let etaMilliseconds: UInt64?
    public let retryCount: UInt32
    public let retryAtMilliseconds: Int64?
    public let retryDeadlineUnknown: Bool
    public let createdAtMilliseconds: Int64
    public let updatedAtMilliseconds: Int64
    public let error: DownloadErrorCategory?
    public let publicationWarning: DownloadErrorCategory?
    public let destinationBytes: Data

    public var destination: String? { String(data: destinationBytes, encoding: .utf8) }

    public var description: String {
        "DownloadSnapshot(id: \(id.rawValue), state: \(state), durableBytes: \(durableBytes))"
    }

    fileprivate init(_ value: dm_snapshot_v1, paths: ArraySlice<UInt8>) throws {
        guard
            let id = DownloadIdentifier(rawValue: value.id),
            let offset = Int(exactly: value.destination_offset),
            let length = Int(exactly: value.destination_length),
            offset <= paths.count, length <= paths.count - offset
        else { throw ManagedDownloadError(.incompatibleABI) }
        let flags = value.flags
        self.id = id
        generation = value.generation
        state = .init(native: value.state)
        receivedBytes = value.received_bytes
        writtenBytes = value.written_bytes
        durableBytes = value.durable_bytes
        initialDurableBytes = value.initial_durable_bytes
        newlyReceivedBytes = value.newly_received_bytes
        expectedLength = flags & UInt32(DM_HAS_TOTAL) != 0 ? value.expected_length : nil
        bytesPerSecond = flags & UInt32(DM_HAS_SPEED) != 0 ? value.bytes_per_second : nil
        etaMilliseconds = flags & UInt32(DM_HAS_ETA) != 0 ? value.eta_ms : nil
        retryCount = value.retry_count
        retryAtMilliseconds = flags & UInt32(DM_HAS_RETRY_DEADLINE) != 0 ? value.retry_at_ms : nil
        retryDeadlineUnknown = flags & UInt32(DM_RETRY_DEADLINE_UNVERIFIED) != 0
        createdAtMilliseconds = value.created_at_ms
        updatedAtMilliseconds = value.updated_at_ms
        error = value.error_code == UInt32(DM_OK) ? nil : .init(native: value.error_code)
        publicationWarning = value.publication_warning == UInt32(DM_OK)
            ? nil : .init(native: value.publication_warning)
        destinationBytes = Data(paths[offset..<(offset + length)])
    }

    fileprivate var hasActiveWork: Bool {
        switch state {
        case .connecting, .downloading, .pausing, .retrying, .verifying: true
        case .finalizing: publicationWarning != .publicationSyncPending
        default: false
        }
    }
}

/// Every native call is submitted to this manager's serial queue. Rust owns the download states.
public final class ManagedDownloads: Sendable {
    private let native: NativeQueue

    private init(_ native: NativeQueue) { self.native = native }

    public static func defaultConfiguration() async throws -> ManagerConfiguration {
        try await NativeQueue().run { _ in
            try checkABI()
            var value = dm_config_v1()
            try ManagedDownloadError.check(dm_v1_config_init(&value))
            return ManagerConfiguration(value)
        }
    }

    public static func open(
        queuePath: String, configuration: ManagerConfiguration? = nil
    ) async throws -> ManagedDownloads {
        let native = NativeQueue()
        try await native.run { state in
            try checkABI()
            let path = Array(queuePath.utf8)
            let pem = Array(configuration?.trustedRootPEM ?? Data())
            var value = try configuration?.native() ?? dm_config_v1()
            var handle: UInt64 = 0
            let code = path.withUnsafeBufferPointer { path in
                pem.withUnsafeBufferPointer { pem in
                    withUnsafePointer(to: &value) { config in
                        dm_v1_open(
                            path.baseAddress, UInt64(path.count), configuration == nil ? nil : config,
                            pem.baseAddress, UInt64(pem.count), &handle
                        )
                    }
                }
            }
            try ManagedDownloadError.check(code)
            state.handle = handle
        }
        return ManagedDownloads(native)
    }

    public func add(
        url: String, destination: String, expectations: DownloadExpectations? = nil
    ) async throws -> DownloadIdentifier {
        try await native.withHandle { handle in
            let expected = try expectations?.native()
            let url = Array(url.utf8)
            let path = Array(destination.utf8)
            var raw: Int64 = 0
            let code = url.withUnsafeBufferPointer { url in
                path.withUnsafeBufferPointer { path in
                    if var record = expected {
                        return dm_v1_add_with_expectations(
                            handle, url.baseAddress, UInt64(url.count), path.baseAddress,
                            UInt64(path.count), &record, &raw
                        )
                    }
                    return dm_v1_add(handle, url.baseAddress, UInt64(url.count),
                              path.baseAddress, UInt64(path.count), &raw)
                }
            }
            try ManagedDownloadError.check(code)
            guard let id = DownloadIdentifier(rawValue: raw) else {
                throw ManagedDownloadError(.incompatibleABI)
            }
            return id
        }
    }

    public func start(_ id: DownloadIdentifier) async throws {
        try await native.withHandle { try ManagedDownloadError.check(dm_v1_start($0, id.rawValue)) }
    }

    public func pause(_ id: DownloadIdentifier) async throws {
        try await native.withHandle { try ManagedDownloadError.check(dm_v1_pause($0, id.rawValue)) }
    }

    public func resume(_ id: DownloadIdentifier) async throws {
        try await native.withHandle { try ManagedDownloadError.check(dm_v1_resume($0, id.rawValue)) }
    }

    public func cancel(_ id: DownloadIdentifier) async throws {
        try await native.withHandle { try ManagedDownloadError.check(dm_v1_cancel($0, id.rawValue)) }
    }

    public func snapshot(_ id: DownloadIdentifier) async throws -> DownloadSnapshot {
        try await native.withHandle { handle in
            var record = dm_snapshot_v1()
            var paths: [UInt8] = []
            for _ in 0..<8 {
                var required: UInt64 = 0
                let code = paths.withUnsafeMutableBufferPointer { bytes in
                    dm_v1_snapshot(handle, id.rawValue, &record, bytes.baseAddress,
                                   UInt64(bytes.count), &required)
                }
                if code == UInt32(DM_BUFFER_TOO_SMALL) {
                    paths = Array(repeating: 0, count: try checkedCount(required))
                } else {
                    try ManagedDownloadError.check(code)
                    let used = try checkedCount(required)
                    guard used <= paths.count else { throw ManagedDownloadError(.incompatibleABI) }
                    return try DownloadSnapshot(record, paths: paths.prefix(used))
                }
            }
            throw ManagedDownloadError(.bufferTooSmall)
        }
    }

    public func list() async throws -> [DownloadSnapshot] {
        try await native.withHandle { handle in
            var records: [dm_snapshot_v1] = []
            var paths: [UInt8] = []
            for _ in 0..<8 {
                var recordsRequired: UInt64 = 0
                var pathsRequired: UInt64 = 0
                let code = records.withUnsafeMutableBufferPointer { rows in
                    paths.withUnsafeMutableBufferPointer { bytes in
                        dm_v1_list(handle, rows.baseAddress, UInt64(rows.count), bytes.baseAddress,
                                   UInt64(bytes.count), &recordsRequired, &pathsRequired)
                    }
                }
                let count = try checkedCount(recordsRequired)
                if code == UInt32(DM_BUFFER_TOO_SMALL) {
                    records = Array(repeating: dm_snapshot_v1(), count: count)
                    paths = Array(repeating: 0, count: try checkedCount(pathsRequired))
                } else {
                    try ManagedDownloadError.check(code)
                    let used = try checkedCount(pathsRequired)
                    guard count <= records.count, used <= paths.count else {
                        throw ManagedDownloadError(.incompatibleABI)
                    }
                    let arena = paths.prefix(used)
                    return try records.prefix(count).map { try DownloadSnapshot($0, paths: arena) }
                }
            }
            throw ManagedDownloadError(.bufferTooSmall)
        }
    }

    /// Poll after starting or resuming a job. The stream ends at idle or terminal state.
    /// Terminating observation leaves the Rust download running.
    public func progress(for id: DownloadIdentifier) -> AsyncThrowingStream<DownloadSnapshot, Error> {
        AsyncThrowingStream(bufferingPolicy: .bufferingNewest(1)) { continuation in
            let task = Task {
                do {
                    while !Task.isCancelled {
                        let value = try await snapshot(id)
                        continuation.yield(value)
                        guard value.hasActiveWork else { break }
                        try await Task.sleep(for: .milliseconds(200))
                    }
                    continuation.finish()
                } catch is CancellationError {
                    continuation.finish()
                } catch {
                    continuation.finish(throwing: error)
                }
            }
            continuation.onTermination = { _ in task.cancel() }
        }
    }

    /// Wait for checkpointing, publication settlement and closure of the queue.
    public func shutdown() async throws {
        try await native.withHandle { try ManagedDownloadError.check(dm_v1_shutdown($0)) }
    }

    /// Invalidate this wrapper. Await shutdown first when the queue must be reopenable immediately.
    public func release() async throws {
        try await native.run { state in
            guard let handle = state.handle else { return }
            try ManagedDownloadError.check(dm_v1_release(handle))
            state.handle = nil
        }
    }
}

private func checkABI() throws {
    guard dm_v1_abi_version() >> 16 == UInt32(DM_ABI_VERSION) >> 16 else {
        throw ManagedDownloadError(.incompatibleABI)
    }
}

private func checkedCount(_ count: UInt64) throws -> Int {
    guard let count = Int(exactly: count) else { throw ManagedDownloadError(.bufferTooSmall) }
    return count
}

/// All accesses to handle are confined to queue. Deinit runs after the last submitted closure releases self.
private final class NativeQueue: @unchecked Sendable {
    private let queue = DispatchQueue(label: "DownloadManagerFFI.swift", qos: .utility)
    fileprivate var handle: UInt64?

    func run<T: Sendable>(_ body: @escaping @Sendable (NativeQueue) throws -> T) async throws -> T {
        try await withCheckedThrowingContinuation { continuation in
            queue.async { [self] in
                continuation.resume(with: Result { try body(self) })
            }
        }
    }

    func withHandle<T: Sendable>(_ body: @escaping @Sendable (UInt64) throws -> T) async throws -> T {
        try await run { state in
            guard let handle = state.handle else { throw ManagedDownloadError(.closed) }
            return try body(handle)
        }
    }

    deinit {
        if let handle {
            queue.async { _ = dm_v1_release(handle) }
        }
    }
}
