import AppKit
import SwiftUI

@main
struct RelayApp: App {
    @NSApplicationDelegateAdaptor(RelayDelegate.self) private var delegate

    var body: some Scene {
        Window("Relay Downloads", id: "downloads") {
            DownloadWindow(model: delegate.model)
            #if RELAY_BUNDLE_CHECK
                .background(DownloadsWindowProbe())
            #endif
        }
        #if RELAY_BUNDLE_CHECK
        .defaultLaunchBehavior(.presented)
        .restorationBehavior(.disabled)
        #endif
        .defaultSize(width: 880, height: 610)
        .windowToolbarStyle(.unifiedCompact(showsTitle: false))
        .commands {
            CommandGroup(replacing: .newItem) {
                Button("New Download…") { delegate.model.presentAdd() }
                    .keyboardShortcut("n")
                    .disabled(!delegate.model.canSubmit)
            }
            CommandMenu("Downloads") {
                Button("Show Details") {
                    if let id = delegate.model.selectedRow?.id { delegate.model.inspect(id) }
                }
                .keyboardShortcut("i")
                .disabled(delegate.model.selectedRow == nil || delegate.model.showingAdd || delegate.model.isClosing)
                Button("Refresh Downloads") { delegate.model.refresh() }
                    .keyboardShortcut("r")
                    .disabled(!delegate.model.canSubmit)
            }
        }

        Settings {
            PreferencesView(model: delegate.model)
        }
    }
}

@MainActor
final class RelayDelegate: NSObject, NSApplicationDelegate {
    #if RELAY_BUNDLE_CHECK
    let model = BundleCheck.isolatedModel()
    #else
    let model = AppModel()
    #endif
    private let termination = AppTermination()

    func applicationDidFinishLaunching(_ notification: Notification) {
        let startup = model.open()
        #if RELAY_BUNDLE_CHECK
        BundleCheck.verifyStartup(model, startup: startup)
        #else
        _ = startup
        #endif
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        termination.request(settle: {
            #if RELAY_BUNDLE_CHECK
            BundleCheck.startingShutdown()
            #endif
            let settled = await self.model.shutdown()
            #if RELAY_BUNDLE_CHECK
            await BundleCheck.verifyShutdown(settled)
            #endif
            return settled
        }, terminate: { sender.terminate(nil) })
    }

    #if RELAY_BUNDLE_CHECK
    func applicationWillTerminate(_ notification: Notification) {
        BundleCheck.verifyTermination()
    }
    #endif
}
