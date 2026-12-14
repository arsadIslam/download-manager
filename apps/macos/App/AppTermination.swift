import AppKit

@MainActor
final class AppTermination {
    private enum Phase { case idle, settling, ready }
    private var phase = Phase.idle

    func request(
        settle: @escaping @MainActor () async -> Bool,
        terminate: @escaping @MainActor () -> Void
    ) -> NSApplication.TerminateReply {
        switch phase {
        case .ready: return .terminateNow
        case .settling: return .terminateCancel
        case .idle:
            phase = .settling
            Task {
                guard await settle() else {
                    phase = .idle
                    return
                }
                phase = .ready
                terminate()
            }
            // AppKit spins a modal loop for .terminateLater. Shutdown needs
            // the normal main loop to run its MainActor tasks and continuations.
            return .terminateCancel
        }
    }
}
