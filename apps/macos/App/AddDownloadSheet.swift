import SwiftUI
import UniformTypeIdentifiers

struct AddDownloadSheet: View {
    @Environment(\.dismiss) private var dismiss
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceMotion) private var reducedMotion
    @Bindable var model: AppModel
    @RelayState private var draft: DownloadDraft
    @RelayState private var editedFilename = false
    @RelayState private var showingPicker = false
    @RelayState private var showingAdvanced = false
    @RelayState private var feedback: String?
    @FocusState private var addressFocused: Bool

    init(model: AppModel) {
        self.model = model
        _draft = RelayState(initialValue: DownloadDraft(
            url: model.addAddress, filename: DownloadDraft.suggestedName(for: model.addAddress),
            folder: model.settings.defaultFolder, startImmediately: model.settings.startImmediately
        ))
    }

    var body: some View {
        let palette = RelayPalette(scheme)
        VStack(alignment: .leading, spacing: RelaySpace.related) {
            HStack(spacing: RelaySpace.medium) {
                Image(systemName: "arrow.down.to.line")
                    .font(.system(size: 16, weight: .medium))
                    .foregroundStyle(palette.accent)
                    .frame(width: 33, height: 33)
                    .background(palette.selected, in: RoundedRectangle(cornerRadius: RelayRadius.control))
                    .accessibilityHidden(true)
                Text("New Download").font(.system(size: 23, weight: .semibold)).tracking(-0.45)
                    .accessibilityAddTraits(.isHeader)
            }
            VStack(alignment: .leading, spacing: RelaySpace.medium) {
                field("Download URL", palette: palette) {
                    TextField("Download URL", text: $draft.url, prompt: Text("https://…"))
                        .focused($addressFocused)
                        .autocorrectionDisabled()
                        .onChange(of: draft.url) { _, url in
                            if !editedFilename { draft.filename = DownloadDraft.suggestedName(for: url) }
                        }
                }
                field("Filename", palette: palette) {
                    TextField("Filename", text: Binding(
                        get: { draft.filename },
                        set: {
                            editedFilename = true
                            draft.filename = $0
                        }
                    ), prompt: Text("Enter a filename"))
                    .autocorrectionDisabled()
                }
                destination(palette)
                Toggle("Start immediately", isOn: $draft.startImmediately)
                    .toggleStyle(.checkbox)
                    .padding(.top, RelaySpace.tiny)
                DisclosureGroup("Advanced Options", isExpanded: $showingAdvanced) {
                    VStack(alignment: .leading, spacing: RelaySpace.medium) {
                        field("Expected length", palette: palette) {
                            TextField("Expected length", text: $draft.expectedLength, prompt: Text("Bytes (optional)"))
                        }
                        field("Trusted SHA-256", palette: palette) {
                            TextField("Trusted SHA-256", text: $draft.expectedDigest,
                                      prompt: Text("Hex digest (optional)"))
                                .font(.system(size: 12, design: .monospaced))
                                .autocorrectionDisabled()
                        }
                    }
                    .padding(.top, RelaySpace.medium)
                }
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(.secondary)
                .transaction { if reducedMotion { $0.animation = nil } }
            }
            .disabled(model.isBusy || model.isClosing)

            if let feedback {
                Label(feedback, systemImage: "exclamationmark.circle")
                    .foregroundStyle(palette.caution)
                    .font(.callout)
            }
            Divider()
            HStack(spacing: RelaySpace.medium) {
                if model.isBusy { ProgressView().controlSize(.small) }
                Spacer()
                Button("Cancel") { dismiss() }
                    .keyboardShortcut(.cancelAction)
                    .disabled(model.isBusy)
                Button(draft.startImmediately ? "Download" : "Add to Queue") { submit() }
                    .buttonStyle(RelayPrimaryButton())
                    .keyboardShortcut(.defaultAction)
                    .disabled(!model.canSubmit)
            }
        }
        .padding(RelaySpace.section)
        .frame(width: 505)
        .background(.regularMaterial)
        .tint(palette.accent)
        .interactiveDismissDisabled(model.isBusy)
        .onAppear { addressFocused = true }
        .fileImporter(isPresented: $showingPicker, allowedContentTypes: [.folder]) { result in
            switch result {
            case .success(let folder): draft.folder = folder
            case .failure: feedback = QueueNotice.message(AppIssue.selectFolder)
            }
        }
    }

    private func caption(_ title: String) -> some View {
        Text(title).font(.system(size: 11.5, weight: .semibold)).foregroundStyle(.secondary)
    }

    private func field<Content: View>(
        _ title: String, palette: RelayPalette, @ViewBuilder content: () -> Content
    ) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            caption(title).accessibilityHidden(true)
            content()
                .textFieldStyle(.plain)
                .font(.system(size: 13))
                .foregroundStyle(Color.primary)
                .accessibilityLabel(title)
                .padding(.horizontal, RelaySpace.medium)
                .frame(minHeight: 34)
                .background(palette.surface, in: RoundedRectangle(cornerRadius: RelayRadius.control))
                .overlay {
                    RoundedRectangle(cornerRadius: RelayRadius.control)
                        .strokeBorder(palette.divider)
                        .allowsHitTesting(false)
                }
        }
    }

    private func destination(_ palette: RelayPalette) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            caption("Save to")
            HStack(spacing: RelaySpace.small) {
                Image(systemName: "folder").foregroundStyle(.secondary)
                Text(draft.folder?.lastPathComponent ?? "Choose a folder")
                    .font(.system(size: 12.5, weight: .medium))
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .help(draft.folder?.path ?? "Choose a destination folder")
                Spacer(minLength: RelaySpace.small)
                Button("Choose…") { showingPicker = true }
                    .controlSize(.small)
                    .accessibilityLabel("Choose destination folder")
            }
            .padding(.horizontal, RelaySpace.medium)
            .frame(minHeight: 34)
            .background(palette.surface, in: RoundedRectangle(cornerRadius: RelayRadius.control))
            .overlay {
                RoundedRectangle(cornerRadius: RelayRadius.control).strokeBorder(palette.divider)
                    .allowsHitTesting(false)
            }
        }
    }

    private func submit() {
        feedback = nil
        if draft.filename.isEmpty && !editedFilename { draft.filename = DownloadDraft.suggestedName(for: draft.url) }
        do {
            _ = try draft.validated()
        } catch {
            if let issue = error as? AppIssue, issue == .invalidLength || issue == .invalidDigest {
                showingAdvanced = true
            }
            feedback = QueueNotice.message(error)
            return
        }
        guard let task = model.add(draft) else { return }
        Task {
            if await task.value {
                draft.url = ""
                dismiss()
            } else if !model.isClosing {
                feedback = model.notice
                model.notice = nil
            }
        }
    }
}
