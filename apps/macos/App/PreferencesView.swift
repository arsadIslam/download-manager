import SwiftUI
import UniformTypeIdentifiers

struct PreferencesView: View {
    @Bindable var model: AppModel
    @RelayState private var directory: String?
    @RelayState private var startImmediately = true
    @RelayState private var retries = ""
    @RelayState private var connect = ""
    @RelayState private var headers = ""
    @RelayState private var bodyTimeout = ""
    @RelayState private var showingPicker = false
    @RelayState private var message: String?

    var body: some View {
        Form {
            Section("Downloads") {
                LabeledContent("Default folder") {
                    HStack {
                        Text(directory ?? "Downloads")
                            .lineLimit(1)
                            .truncationMode(.middle)
                            .foregroundStyle(.secondary)
                        Button("Choose…") { showingPicker = true }
                            .accessibilityLabel("Choose default download folder")
                        if directory != nil { Button("Reset") { directory = nil } }
                    }
                }
                Toggle("Start new downloads immediately", isOn: $startImmediately)
            }
            Section("Transfers") {
                TextField("Maximum retries", text: $retries,
                          prompt: Text(model.defaults.map { String($0.maxRetries) } ?? "Engine default"))
                TextField("Connect timeout (seconds)", text: $connect,
                          prompt: Text(defaultSeconds(model.defaults?.connectTimeoutMilliseconds)))
                TextField("Header timeout (seconds)", text: $headers,
                          prompt: Text(defaultSeconds(model.defaults?.headerTimeoutMilliseconds)))
                TextField("Body stall timeout (seconds)", text: $bodyTimeout,
                          prompt: Text(defaultSeconds(model.defaults?.bodyTimeoutMilliseconds)))
                Text("Transfer settings apply the next time Relay opens.")
                    .font(.callout).foregroundStyle(.secondary)
            }
            if let message { Text(message).font(.callout) }
            Button("Save Settings") { save() }
                .keyboardShortcut(.defaultAction)
        }
        .formStyle(.grouped)
        .frame(width: 530)
        .disabled(!model.canSubmit)
        .onAppear { read(model.settings) }
        .onChange(of: model.settings) { _, settings in read(settings) }
        .fileImporter(isPresented: $showingPicker, allowedContentTypes: [.folder]) { result in
            switch result {
            case .success(let folder): directory = folder.path
            case .failure: message = QueueNotice.message(AppIssue.selectFolder)
            }
        }
    }

    private func defaultSeconds(_ milliseconds: UInt64?) -> String {
        milliseconds.map { String($0 / 1_000) } ?? "Engine default"
    }

    private func read(_ settings: AppSettings) {
        directory = settings.directory
        startImmediately = settings.startImmediately
        retries = settings.retries.map(String.init) ?? ""
        connect = settings.connectSeconds.map(String.init) ?? ""
        headers = settings.headersSeconds.map(String.init) ?? ""
        bodyTimeout = settings.bodySeconds.map(String.init) ?? ""
    }

    private func save() {
        do {
            let preferences = try AppSettings(
                directory: directory, startImmediately: startImmediately,
                retries: optionalDecimal(retries, as: UInt32.self, error: .invalidSettings),
                connectSeconds: optionalDecimal(connect, as: UInt64.self, error: .invalidSettings),
                headersSeconds: optionalDecimal(headers, as: UInt64.self, error: .invalidSettings),
                bodySeconds: optionalDecimal(bodyTimeout, as: UInt64.self, error: .invalidSettings)
            )
            guard let task = model.save(preferences) else { return }
            Task { message = await task.value ? "Settings saved." : model.notice }
        } catch {
            message = QueueNotice.message(error)
        }
    }
}
