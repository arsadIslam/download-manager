import ManagedDownloadClient
import SwiftUI
import UniformTypeIdentifiers

struct DownloadWindow: View {
    @Bindable var model: AppModel
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceMotion) private var reducedMotion
    @FocusState private var searchFocused: Bool
    @FocusState private var listFocused: Bool
    @RelayState private var expandingSearch = false
    @RelayState private var dragTarget = false

    var body: some View {
        let palette = RelayPalette(scheme)
        VStack(spacing: 0) {
            header(palette)
            if model.isReady {
                navigation(palette)
                    .padding(.bottom, RelaySpace.small)
            }
            if let notice = model.notice, !model.showingAdd {
                noticeBar(notice, palette)
                    .padding(.horizontal, RelaySpace.page)
                    .padding(.bottom, RelaySpace.medium)
            }
            if model.visibleRows.isEmpty {
                emptyContent(palette)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                downloads(palette)
            }
        }
        .frame(minWidth: 700, minHeight: 462)
        .background(palette.canvas)
        .tint(palette.accent)
        .overlay {
            if dragTarget && model.canSubmit && !model.showingAdd && model.inspectedID == nil {
                RoundedRectangle(cornerRadius: RelayRadius.row)
                    .strokeBorder(palette.accent.opacity(0.65), style: StrokeStyle(lineWidth: 1.5, dash: [6, 4]))
                    .padding(RelaySpace.small)
                    .allowsHitTesting(false)
                    .accessibilityHidden(true)
            }
        }
        .onDrop(of: [.url, .plainText], isTargeted: $dragTarget, perform: receiveDrop)
        .sheet(isPresented: $model.showingAdd, onDismiss: model.clearAddAddress) {
            AddDownloadSheet(model: model)
        }
        .sheet(isPresented: Binding(
            get: { model.inspectedID != nil },
            set: { if !$0 { model.inspect(nil) } }
        )) {
            DownloadInspector(model: model)
        }
    }

    private func header(_ palette: RelayPalette) -> some View {
        HStack(spacing: RelaySpace.medium) {
            Text("Downloads")
                .font(.system(size: 32, weight: .semibold))
                .tracking(-1.0)
                .accessibilityAddTraits(.isHeader)
            Spacer()
            if expandingSearch {
                HStack(spacing: RelaySpace.small) {
                    Image(systemName: "magnifyingglass").foregroundStyle(.secondary)
                    TextField("Search downloads", text: $model.search)
                        .textFieldStyle(.plain)
                        .focused($searchFocused)
                        .onExitCommand(perform: endSearch)
                    Button("Close search", systemImage: "xmark.circle.fill", action: endSearch)
                        .labelStyle(.iconOnly)
                        .buttonStyle(.plain)
                        .foregroundStyle(.secondary)
                        .keyboardShortcut("f", modifiers: .command)
                }
                .font(.system(size: 13))
                .padding(.horizontal, RelaySpace.medium)
                .frame(width: 218, height: 33)
                .background(palette.surface, in: RoundedRectangle(cornerRadius: RelayRadius.control))
                .overlay {
                    RoundedRectangle(cornerRadius: RelayRadius.control)
                        .strokeBorder(palette.divider)
                        .allowsHitTesting(false)
                }
            } else {
                Button("Search downloads", systemImage: "magnifyingglass") {
                    withAnimation(reducedMotion ? nil : .easeOut(duration: 0.16)) { expandingSearch = true }
                    searchFocused = true
                }
                .labelStyle(.iconOnly)
                .buttonStyle(.plain)
                .font(.system(size: 15, weight: .medium))
                .foregroundStyle(.secondary)
                .frame(width: 30, height: 33)
                .keyboardShortcut("f", modifiers: .command)
                .help("Search Downloads (⌘F)")
            }
            if model.isClosing {
                ProgressView("Closing Relay…").controlSize(.small)
            } else {
                Button("New Download", systemImage: "plus") { model.presentAdd() }
                    .buttonStyle(RelayPrimaryButton())
                    .disabled(!model.canSubmit)
                    .help("New Download (⌘N)")
            }
        }
        .padding(.horizontal, RelaySpace.page)
        .padding(.top, RelaySpace.section)
        .padding(.bottom, RelaySpace.related)
    }

    private func navigation(_ palette: RelayPalette) -> some View {
        let activity = TransferActivity(rows: model.rows)
        return VStack(spacing: RelaySpace.medium) {
            HStack(spacing: RelaySpace.related) {
                HStack(spacing: RelaySpace.tiny) {
                    ForEach(QueueFilter.allCases) { filter in
                        Button(filter.label) { model.filter = filter }
                            .buttonStyle(.plain)
                            .font(.system(size: 12, weight: model.filter == filter ? .semibold : .medium))
                            .foregroundStyle(model.filter == filter ? Color.primary : Color.secondary)
                            .padding(.horizontal, 11)
                            .frame(minHeight: 29)
                            .background(
                                model.filter == filter ? palette.surface : .clear,
                                in: RoundedRectangle(cornerRadius: RelayRadius.control)
                            )
                            .overlay {
                                if model.filter == filter {
                                    RoundedRectangle(cornerRadius: RelayRadius.control)
                                        .strokeBorder(palette.divider)
                                        .allowsHitTesting(false)
                                }
                            }
                            .accessibilityAddTraits(model.filter == filter ? [.isSelected] : [])
                    }
                }
                .accessibilityLabel("Download filters")
                Spacer(minLength: 0)

                if activity.activeCount > 0 {
                    HStack(spacing: 6) {
                        Circle().fill(palette.accent).frame(width: 5, height: 5)
                        Text("\(activity.activeCount) active")
                        if let rate = activity.rate {
                            Text(displayRate(rate)).monospacedDigit()
                                .help(activity.measuredCount == activity.activeCount
                                      ? "Total measured transfer speed" : "Speed from transfers reporting a rate")
                        }
                    }
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: true, vertical: false)
                    .accessibilityElement(children: .combine)
                }
            }
            Rectangle().fill(palette.divider).frame(height: 1)
        }
        .padding(.horizontal, RelaySpace.page)
    }

    private func downloads(_ palette: RelayPalette) -> some View {
        let rows = model.visibleRows
        return ScrollViewReader { reader in
            ScrollView {
                LazyVStack(spacing: RelaySpace.tiny) {
                    ForEach(rows) { row in
                        DownloadRow(row: row, selected: row.id == model.selection, model: model) {
                            model.selection = row.id
                            listFocused = true
                        }
                        .id(row.id)
                    }
                }
                .padding(.horizontal, RelaySpace.page - RelaySpace.medium)
                .padding(.bottom, RelaySpace.section)
                .padding(.top, RelaySpace.tiny)
            }
            .focusable()
            .focusEffectDisabled()
            .focused($listFocused)
            .onMoveCommand { direction in
                let offset: Int
                switch direction {
                case .up: offset = -1
                case .down: offset = 1
                default: return
                }
                if let selected = rows.firstIndex(where: { $0.id == model.selection }) {
                    let next = min(max(selected + offset, 0), rows.count - 1)
                    model.selection = rows[next].id
                } else {
                    model.selection = direction == .up ? rows.last?.id : rows.first?.id
                }
            }
            .onKeyPress(.return) {
                guard let id = model.selectedRow?.id else { return .ignored }
                model.inspect(id)
                return .handled
            }
            .onChange(of: model.selection) { _, id in
                if let id, rows.contains(where: { $0.id == id }) { reader.scrollTo(id) }
            }
            .accessibilityLabel("Downloads")
        }
    }

    @ViewBuilder
    private func emptyContent(_ palette: RelayPalette) -> some View {
        if model.isClosing {
            Color.clear.accessibilityHidden(true)
        } else if !model.isReady && model.isBusy {
            ProgressView("Opening queue…").controlSize(.small)
        } else if !model.isReady {
            emptyMessage("Queue unavailable", symbol: "externaldrive.badge.exclamationmark", palette: palette) {
                Button("Open Queue Again") { model.open() }.buttonStyle(.bordered)
            }
        } else if model.rows.isEmpty {
            emptyMessage("Your downloads will appear here", symbol: "arrow.down.to.line", palette: palette) {
                Text("Paste a link or drop a URL into this window.")
                    .font(.system(size: 13))
                    .foregroundStyle(.secondary)
                Button("Add Download", systemImage: "plus") { model.presentAdd() }
                    .buttonStyle(.bordered)
                    .disabled(!model.canSubmit)
                    .padding(.top, RelaySpace.small)
            }
        } else if !model.search.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            emptyMessage("No matching downloads", symbol: "magnifyingglass", palette: palette) {
                Button("Clear Search", action: endSearch).buttonStyle(.bordered)
            }
        } else {
            emptyMessage("No \(model.filter.rawValue.lowercased()) downloads", symbol: "line.3.horizontal.decrease",
                         palette: palette) {
                Button("View All Downloads") { model.filter = .all }.buttonStyle(.bordered)
            }
        }
    }

    private func emptyMessage<Actions: View>(
        _ title: String, symbol: String, palette: RelayPalette, @ViewBuilder actions: () -> Actions
    ) -> some View {
        VStack(spacing: RelaySpace.medium) {
            Image(systemName: symbol)
                .font(.system(size: 24, weight: .regular))
                .foregroundStyle(palette.accent)
                .frame(width: 56, height: 56)
                .background(palette.surface, in: RoundedRectangle(cornerRadius: RelayRadius.symbol))
                .overlay {
                    RoundedRectangle(cornerRadius: RelayRadius.symbol).strokeBorder(palette.divider)
                }
                .accessibilityHidden(true)
                .padding(.bottom, RelaySpace.tiny)
            Text(title).font(.system(size: 19, weight: .semibold)).tracking(-0.25)
            actions()
        }
        .padding(RelaySpace.section)
        .padding(.bottom, RelaySpace.section)
    }

    private func noticeBar(_ notice: String, _ palette: RelayPalette) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: RelaySpace.small) {
            Image(systemName: "exclamationmark.circle").foregroundStyle(palette.caution)
            Text(notice).font(.callout)
            Spacer()
            Button("Dismiss", systemImage: "xmark") { model.notice = nil }
                .labelStyle(.iconOnly)
                .buttonStyle(.borderless)
        }
        .padding(RelaySpace.medium)
        .background(palette.surface, in: RoundedRectangle(cornerRadius: RelayRadius.control))
    }

    private func endSearch() {
        model.search = ""
        searchFocused = false
        listFocused = true
        withAnimation(reducedMotion ? nil : .easeOut(duration: 0.16)) { expandingSearch = false }
    }

    private func receiveDrop(_ providers: [NSItemProvider]) -> Bool {
        guard model.canSubmit, !model.showingAdd, model.inspectedID == nil else { return false }
        if let provider = providers.first(where: { $0.canLoadObject(ofClass: NSURL.self) }) {
            _ = provider.loadObject(ofClass: NSURL.self) { object, _ in
                let text = (object as? NSURL)?.absoluteString
                Task { @MainActor in acceptDrop(text) }
            }
            return true
        }
        if let provider = providers.first(where: { $0.canLoadObject(ofClass: NSString.self) }) {
            _ = provider.loadObject(ofClass: NSString.self) { object, _ in
                let text = object as? String
                Task { @MainActor in acceptDrop(text) }
            }
            return true
        }
        return false
    }

    private func acceptDrop(_ text: String?) {
        if let text, let address = DownloadDraft.validatedAddress(text) {
            model.presentAdd(address: address)
        } else {
            model.notice = QueueNotice.message(AppIssue.invalidURL)
        }
    }
}
