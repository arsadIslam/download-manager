import AppKit
import Foundation
import QuartzCore
import ManagedDownloadClient

/// Runs only in the disposable GUI check bundle.
@MainActor
enum RelayCapture {
    private struct CaptureError: LocalizedError {
        let errorDescription: String?
        init(_ message: String) { errorDescription = message }
    }

    static func run(model: AppModel, window: NSWindow, scratch: URL, base: URL) async throws {
        guard base.scheme == "http", base.host == "127.0.0.1", base.port != nil else {
            throw CaptureError("the capture fixture must be on loopback")
        }

        let fixture = scratch.appendingPathComponent("Downloads", isDirectory: true)
        let output = scratch.appendingPathComponent("captures", isDirectory: true)
        try await Task.detached(priority: .utility) {
            try FileManager.default.createDirectory(at: fixture, withIntermediateDirectories: false)
            try FileManager.default.createDirectory(at: output, withIntermediateDirectories: false)
        }.value

        var settings = model.settings
        settings.directory = fixture.path
        guard await model.save(settings)?.value == true else { throw CaptureError("could not set capture folder") }
        try await capture("empty", window, in: output)

        model.presentAdd(address: base.appendingPathComponent("release-notes.txt").absoluteString)
        let addWindow = try await visibleSheet(window)
        try await capture("add-download", addWindow, in: output)
        model.showingAdd = false
        try await wait("Add Download did not dismiss") { window.attachedSheet == nil }

        for filename in ["release-notes.txt", "project-reference.zip"] {
            let id = try await queue(filename, model: model, folder: fixture, base: base)
            try await wait("fixture did not complete") { model.rows.first { $0.id == id }?.state == .completed }
        }
        model.selection = nil
        model.filter = .completed
        try await capture("completed", window, in: output)

        let transfer = try await queue("relay-design-assets.zip", model: model, folder: fixture, base: base)
        try await wait("no measured active fixture") {
            model.rows.contains { $0.id == transfer && $0.written >= 1_048_576 && $0.measuredRate != nil }
        }
        try await capture("active", window, in: output)

        model.inspect(transfer)
        let inspector = try await visibleSheet(window)
        try await wait("no consecutive real samples for the inspector") { model.speedHistory.samples.count >= 3 }
        try await capture("inspector", inspector, in: output)
        model.inspect(nil)
        try await wait("inspector did not dismiss") { window.attachedSheet == nil }
    }

    private static func queue(
        _ filename: String, model: AppModel, folder: URL, base: URL
    ) async throws -> DownloadIdentifier {
        let draft = DownloadDraft(url: base.appendingPathComponent(filename).absoluteString,
                                  filename: filename, folder: folder)
        guard await model.add(draft)?.value == true, let id = model.selection else {
            throw CaptureError("could not queue the capture fixture")
        }
        return id
    }

    private static func visibleSheet(_ parent: NSWindow) async throws -> NSWindow {
        try await wait("the sheet did not present a visible window") { parent.attachedSheet?.isVisible == true }
        guard let sheet = parent.attachedSheet else { throw CaptureError("sheet disappeared before capture") }
        return sheet
    }

    private static func capture(_ name: String, _ window: NSWindow, in folder: URL) async throws {
        for (suffix, appearance) in [("light", NSAppearance.Name.aqua), ("dark", .darkAqua)] {
            let appearance = NSAppearance(named: appearance)
            NSApp.appearance = appearance
            window.appearance = appearance
            // Let the new appearance reach SwiftUI before caching this app's own content.
            try await Task.sleep(for: .milliseconds(180))
            guard window.isVisible, let view = window.contentView else {
                throw CaptureError("no visible content for \(name)")
            }
            view.wantsLayer = true
            view.layoutSubtreeIfNeeded()
            view.displayIfNeeded()
            let bounds = view.bounds
            let scale = window.backingScaleFactor
            guard !bounds.isEmpty, let bitmap = view.bitmapImageRepForCachingDisplay(in: bounds),
                  let context = CGContext(
                    data: nil, width: Int(ceil(bounds.width * scale)), height: Int(ceil(bounds.height * scale)),
                    bitsPerComponent: 8, bytesPerRow: 0,
                    space: CGColorSpace(name: CGColorSpace.sRGB)!,
                    bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
                  )
            else { throw CaptureError("could not allocate the \(name) capture") }
            // SwiftUI's layers and native controls have separate drawing surfaces.
            context.scaleBy(x: scale, y: scale)
            if let layer = view.layer {
                context.saveGState()
                context.translateBy(x: 0, y: bounds.height)
                context.scaleBy(x: 1, y: -1)
                layer.render(in: context)
                context.restoreGState()
            }
            view.cacheDisplay(in: bounds, to: bitmap)
            if let native = bitmap.cgImage { context.draw(native, in: CGRect(origin: .zero, size: bounds.size)) }
            guard let image = context.makeImage(),
                  let png = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:])
            else { throw CaptureError("could not encode the \(name) capture") }
            let output = folder.appendingPathComponent("\(name)-\(suffix).png")
            try await Task.detached(priority: .utility) { try png.write(to: output, options: .atomic) }.value
        }
    }

    private static func wait(_ message: String, until ready: () -> Bool) async throws {
        let clock = ContinuousClock()
        let deadline = clock.now + .seconds(8)
        while !ready() {
            guard clock.now < deadline else { throw CaptureError(message) }
            try await Task.sleep(for: .milliseconds(50))
        }
    }
}
