import AppKit
import Darwin
import Foundation

private struct CheckFailure: Error {
    let message: String
    init(_ message: String) { self.message = message }
}

@main
@MainActor
struct BundleCheckLauncher {
    static func main() async {
        do {
            try await run()
        } catch let failure as CheckFailure {
            FileHandle.standardError.write(Data("Bundle check: \(failure.message)\n".utf8))
            exit(1)
        } catch {
            let error = error as NSError
            FileHandle.standardError.write(Data("Bundle check: \(error.domain) (\(error.code))\n".utf8))
            exit(1)
        }
    }

    private static func run() async throws {
        guard CommandLine.arguments.count == 2 else { throw CheckFailure("missing isolated run directory") }
        let scratch = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true).resolvingSymlinksInPath()
        let bundle = scratch.appendingPathComponent("Relay Bundle Check.app", isDirectory: true)
        let identifier = "org.relaydownloads.local.\(scratch.lastPathComponent)"
        guard scratch.lastPathComponent.hasPrefix("check."),
              Bundle(url: bundle)?.bundleIdentifier == identifier
        else { throw CheckFailure("invalid isolated bundle at launch") }

        let report = scratch.appendingPathComponent("gui-result")
        guard !FileManager.default.fileExists(atPath: report.path) else {
            throw CheckFailure("run directory already has a result")
        }
        let config = NSWorkspace.OpenConfiguration()
        config.createsNewApplicationInstance = true
        config.allowsRunningApplicationSubstitution = false
        config.activates = true
        config.hidesOthers = false
        config.addsToRecentItems = false
        config.promptsUserIfNeeded = false
        let app: NSRunningApplication
        do {
            app = try await NSWorkspace.shared.openApplication(at: bundle, configuration: config)
        } catch {
            let error = error as NSError
            let underlying = (error.userInfo[NSUnderlyingErrorKey] as? NSError).map {
                ", underlying \($0.domain) \($0.code)"
            } ?? ""
            throw CheckFailure("LaunchServices could not open the check bundle (\(error.domain) \(error.code)\(underlying))")
        }

        guard app.bundleIdentifier == identifier,
              app.bundleURL?.resolvingSymlinksInPath().path == bundle.resolvingSymlinksInPath().path
        else { throw CheckFailure("LaunchServices returned an unexpected instance") }
        defer {
            if !app.isTerminated { _ = app.forceTerminate() }
        }

        let clock = ContinuousClock()
        let deadline = clock.now + .seconds(25)
        while !app.isTerminated {
            guard clock.now < deadline else {
                throw CheckFailure("check process did not exit; last report: \(read(report))")
            }
            try await Task.sleep(for: .milliseconds(50))
        }
        let result = read(report)
        guard result.hasPrefix("passed\n") else { throw CheckFailure(result) }
        print(result.dropFirst("passed\n".count))
    }

    private static func read(_ url: URL) -> String {
        (try? String(contentsOf: url, encoding: .utf8)) ?? "no report from the app"
    }
}
