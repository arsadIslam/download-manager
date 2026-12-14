import Darwin
import Foundation
import ManagedDownloadClient

struct AppSettings: Codable, Equatable, Sendable {
    var directory: String?
    var startImmediately = true
    var retries: UInt32?
    var connectSeconds: UInt64?
    var headersSeconds: UInt64?
    var bodySeconds: UInt64?

    var defaultFolder: URL? {
        if let directory { return URL(fileURLWithPath: directory, isDirectory: true) }
        return FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask).first
    }

    func applying(to base: ManagerConfiguration) throws -> ManagerConfiguration {
        var config = base
        if let retries { config.maxRetries = retries }
        if let connectSeconds { config.connectTimeoutMilliseconds = try milliseconds(connectSeconds) }
        if let headersSeconds { config.headerTimeoutMilliseconds = try milliseconds(headersSeconds) }
        if let bodySeconds { config.bodyTimeoutMilliseconds = try milliseconds(bodySeconds) }
        return config
    }

    private func milliseconds(_ seconds: UInt64) throws -> UInt64 {
        let (value, overflow) = seconds.multipliedReportingOverflow(by: 1_000)
        guard seconds > 0, !overflow else { throw AppIssue.invalidSettings }
        return value
    }
}

enum AppIssue: Error, Equatable {
    case invalidURL, invalidName, invalidLength, invalidDigest, selectFolder, inaccessibleFolder
    case existingDestination, privateStorage, unreadableSettings, invalidSettings
}

struct DownloadDraft: Sendable {
    var url = ""
    var filename = ""
    var folder: URL?
    var expectedLength = ""
    var expectedDigest = ""
    var startImmediately = true

    static func suggestedName(for address: String) -> String {
        guard let path = URLComponents(string: address)?.percentEncodedPath,
              let segment = path.split(separator: "/", omittingEmptySubsequences: false).last,
              let name = String(segment).removingPercentEncoding, validName(name)
        else { return "" }
        return name
    }

    static func validatedAddress(_ text: String) -> String? {
        let address = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let url = URLComponents(string: address), let scheme = url.scheme?.lowercased(),
              scheme == "http" || scheme == "https", let host = url.host, !host.isEmpty,
              url.user == nil, url.password == nil, !address.utf8.contains(0)
        else { return nil }
        return address
    }

    func validated() throws -> DownloadRequest {
        guard let address = Self.validatedAddress(url) else { throw AppIssue.invalidURL }
        guard Self.validName(filename) else { throw AppIssue.invalidName }
        guard let folder, folder.isFileURL else { throw AppIssue.selectFolder }

        let length = try optionalDecimal(expectedLength, as: UInt64.self, error: .invalidLength)
        let digest = expectedDigest.trimmingCharacters(in: .whitespacesAndNewlines)
        let bytes: Data?
        if digest.isEmpty {
            bytes = nil
        } else {
            let hex = Array(digest.utf8)
            guard hex.count == 64 else { throw AppIssue.invalidDigest }
            var decoded = Data()
            for offset in stride(from: 0, to: hex.count, by: 2) {
                guard let high = Self.nibble(hex[offset]), let low = Self.nibble(hex[offset + 1])
                else { throw AppIssue.invalidDigest }
                decoded.append((high << 4) | low)
            }
            bytes = decoded
        }

        return DownloadRequest(
            address: address, folder: folder, filename: filename,
            expectations: .init(length: length, sha256: bytes),
            startImmediately: startImmediately
        )
    }

    private static func validName(_ name: String) -> Bool {
        !name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && name != "." && name != ".." && !name.utf8.contains(47)
            && !name.unicodeScalars.contains(where: { CharacterSet.controlCharacters.contains($0) })
    }

    private static func nibble(_ byte: UInt8) -> UInt8? {
        switch byte {
        case 48...57: byte - 48
        case 65...70: byte - 55
        case 97...102: byte - 87
        default: nil
        }
    }
}

func optionalDecimal<T: FixedWidthInteger>(
    _ text: String, as _: T.Type, error: AppIssue
) throws -> T? {
    let value = text.trimmingCharacters(in: .whitespacesAndNewlines)
    if value.isEmpty { return nil }
    guard value.utf8.allSatisfy({ (48...57).contains($0) }), let number = T(value) else { throw error }
    return number
}

struct DownloadRequest: Sendable {
    let address: String
    let folder: URL
    let filename: String
    let expectations: DownloadExpectations
    let startImmediately: Bool

    var destination: URL { folder.appendingPathComponent(filename, isDirectory: false) }
}

/// Local user filesystem access for the ad hoc signed development build.
enum DestinationAccess {
    static func checkFolder(_ folder: URL) throws {
        var info = stat()
        guard folder.isFileURL, !folder.path.utf8.contains(0),
              stat(folder.path, &info) == 0, info.st_mode & S_IFMT == S_IFDIR,
              access(folder.path, W_OK | X_OK) == 0
        else { throw AppIssue.inaccessibleFolder }
    }

    static func checkNewDestination(_ request: DownloadRequest) throws {
        try checkFolder(request.folder)
        var info = stat()
        if lstat(request.destination.path, &info) == 0 { throw AppIssue.existingDestination }
        guard errno == ENOENT else { throw AppIssue.inaccessibleFolder }
    }
}

struct AppStore: Sendable {
    let root: URL
    var queuePath: String { root.appendingPathComponent("Queue", isDirectory: true).path }

    static func userStore() throws -> AppStore {
        let support = try FileManager.default.url(
            for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true
        )
        return AppStore(root: support.appendingPathComponent("Relay Downloads", isDirectory: true))
    }

    func load() throws -> AppSettings {
        let directory = try openRoot()
        defer { close(directory) }
        let file = openat(directory, "settings.json", O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK)
        if file < 0, errno == ENOENT { return AppSettings() }
        guard file >= 0 else { throw AppIssue.unreadableSettings }
        let handle = FileHandle(fileDescriptor: file, closeOnDealloc: true)
        do {
            guard try privateEntry(file, kind: S_IFREG), let data = try handle.read(upToCount: 65_537),
                  data.count <= 65_536
            else { throw AppIssue.unreadableSettings }
            return try JSONDecoder().decode(AppSettings.self, from: data)
        } catch {
            throw AppIssue.unreadableSettings
        }
    }

    func save(_ settings: AppSettings) throws {
        let directory = try openRoot()
        defer { close(directory) }
        let current = openat(directory, "settings.json", O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK)
        if current >= 0 {
            defer { close(current) }
            guard try privateEntry(current, kind: S_IFREG) else { throw AppIssue.unreadableSettings }
        } else if errno != ENOENT {
            throw AppIssue.unreadableSettings
        }
        let temporary = ".settings-\(UUID().uuidString)"
        let file = openat(directory, temporary, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC | O_NOFOLLOW, 0o600)
        guard file >= 0 else { throw AppIssue.privateStorage }
        let handle = FileHandle(fileDescriptor: file, closeOnDealloc: true)
        var renamed = false
        defer { if !renamed { _ = unlinkat(directory, temporary, 0) } }
        guard try privateEntry(file, kind: S_IFREG) else { throw AppIssue.privateStorage }
        try handle.write(contentsOf: JSONEncoder().encode(settings))
        try handle.synchronize()
        guard renameat(directory, temporary, directory, "settings.json") == 0
        else { throw AppIssue.privateStorage }
        renamed = true
        guard fsync(directory) == 0 else { throw AppIssue.privateStorage }
    }

    private func openRoot() throws -> Int32 {
        if mkdir(root.path, 0o700) != 0, errno != EEXIST { throw AppIssue.privateStorage }
        let file = open(root.path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        guard file >= 0 else { throw AppIssue.privateStorage }
        do {
            guard try privateEntry(file, kind: S_IFDIR) else { throw AppIssue.privateStorage }
            return file
        } catch {
            close(file)
            throw error
        }
    }

    private func privateEntry(_ file: Int32, kind: mode_t) throws -> Bool {
        var info = stat()
        guard fstat(file, &info) == 0 else { throw AppIssue.privateStorage }
        guard info.st_mode & S_IFMT == kind, info.st_uid == geteuid(), info.st_mode & 0o077 == 0,
              kind != S_IFREG || info.st_nlink == 1
        else { return false }
        if let acl = acl_get_fd_np(file, ACL_TYPE_EXTENDED) {
            acl_free(UnsafeMutableRawPointer(acl))
            return false
        }
        return errno == ENOENT
    }
}
