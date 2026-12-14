import AppKit
import Darwin
import Foundation
import ManagedDownloadClient
import SwiftUI

struct DownloadsWindowProbe: NSViewRepresentable {
    func makeNSView(context: Context) -> DownloadsProbeView { DownloadsProbeView() }
    func updateNSView(_ view: DownloadsProbeView, context: Context) {}
}

final class DownloadsProbeView: NSView {
    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        if let window { BundleCheck.attached(to: window) }
    }
}

@MainActor
enum BundleCheck {
    private static let scratch = Bundle.main.bundleURL.deletingLastPathComponent()
    private static weak var downloadsWindow: NSWindow?
    private static var didAttach = false
    private static var verifiedIDs: Set<DownloadIdentifier>?
    private static var settledQueue = false
    private static func makeModel() -> AppModel {
        let store = AppStore(root: scratch.appendingPathComponent("Support", isDirectory: true))
        return AppModel(locateStore: { store })
    }

    static func isolatedModel() -> AppModel {
        let bundle = Bundle.main
        guard scratch.lastPathComponent.hasPrefix("check."),
              bundle.bundleIdentifier == "org.relaydownloads.local.\(scratch.lastPathComponent)",
              bundle.bundleURL.lastPathComponent == "Relay Bundle Check.app"
        else { fail("invalid isolated check bundle") }
        record("AppKit delegate initialized")
        return makeModel()
    }

    static func attached(to window: NSWindow) {
        downloadsWindow = window
        didAttach = true
    }

    static func verifyStartup(_ model: AppModel, startup: Task<Bool, Never>?) {
        record("AppKit finished launching")
        Task {
            guard await startup?.value == true else { fail("isolated queue did not open") }
            record("isolated queue opened")
            let clock = ContinuousClock()
            let deadline = clock.now + .seconds(8)
            while downloadsWindow?.isVisible != true || downloadsWindow?.isMiniaturized == true || NSApp.isHidden {
                guard clock.now < deadline else {
                    let attached = didAttach ? "attached" : "never attached"
                    let visible = downloadsWindow?.isVisible == true
                    let minimized = downloadsWindow?.isMiniaturized == true
                    fail("Downloads scene \(attached), visible=\(visible), minimized=\(minimized), "
                         + "appHidden=\(NSApp.isHidden), appActive=\(NSApp.isActive), windowCount=\(NSApp.windows.count)")
                }
                try? await Task.sleep(for: .milliseconds(50))
            }
            record("Downloads scene is visible")
            let captureSource = scratch.appendingPathComponent("capture-url")
            if FileManager.default.fileExists(atPath: captureSource.path) {
                do {
                    let value = try String(contentsOf: captureSource, encoding: .utf8)
                    guard let base = URL(string: value), let window = downloadsWindow
                    else { fail("invalid capture configuration") }
                    try await RelayCapture.run(model: model, window: window, scratch: scratch, base: base)
                } catch { fail(error.localizedDescription) }
            } else {
                let draft = DownloadDraft(url: "https://example.invalid/gui-check", filename: "queued",
                                          folder: scratch, expectedLength: "0", startImmediately: false)
                guard await model.add(draft)?.value == true, model.selectedRow?.state == .queued else {
                    fail("visible window's queue did not accept the fixture")
                }
            }
            verifiedIDs = Set(model.rows.map(\.id))
            record("visible Downloads window and isolated queue verified")
            NSApp.terminate(nil)
        }
    }

    static func startingShutdown() {
        guard verifiedIDs != nil else { fail("AppKit received Quit before queue verification") }
        record("AppKit quit requested; settling Rust queue")
    }

    static func verifyShutdown(_ settled: Bool) async {
        guard let verifiedIDs, settled else { fail("AppKit termination did not settle the verified queue") }
        record("Rust shutdown settled; checking isolated queue ownership")
        let reopened = makeModel()
        guard await reopened.open()?.value == true else { fail("could not reopen the isolated queue before process exit") }
        let reopenedIDs = Set(reopened.rows.map(\.id))
        guard await reopened.shutdown(), reopenedIDs == verifiedIDs, !verifiedIDs.isEmpty else {
            fail("could not verify and close the reopened isolated queue")
        }
        settledQueue = true
        record("isolated queue reopened and closed; allowing AppKit to quit")
    }

    static func verifyTermination() {
        guard settledQueue else { fail("app terminated before Rust shutdown settled") }
        record("passed\nRelay window opened with a real queue\n"
               + "Relay settled Rust and reopened the isolated queue before AppKit termination")
    }

    private static func record(_ text: String) {
        do {
            try Data(text.utf8).write(to: scratch.appendingPathComponent("gui-result"), options: .atomic)
        } catch {
            FileHandle.standardError.write(Data("Bundle check: could not report its result\n".utf8))
            exit(1)
        }
    }

    private static func fail(_ text: String) -> Never {
        record("failed\n\(text)")
        exit(1)
    }
}
