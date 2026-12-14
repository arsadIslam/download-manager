import AppKit
import ManagedDownloadClient
import SwiftUI
import UniformTypeIdentifiers

struct DownloadRow: View {
    let row: QueueRow
    let selected: Bool
    let model: AppModel
    let select: () -> Void
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceMotion) private var reducedMotion
    @RelayState private var hovering = false

    var body: some View {
        let palette = RelayPalette(scheme)
        let background = selected ? palette.selected : hovering ? palette.hover : .clear
        HStack(spacing: RelaySpace.related) {
            HStack(alignment: .center, spacing: RelaySpace.medium) {
                RelayFileIcon(filename: row.filename)
                    .opacity(row.state == .completed ? 0.76 : 1)
                VStack(alignment: .leading, spacing: RelaySpace.tiny) {
                    Text(row.filename)
                        .font(.system(size: 14, weight: row.state == .completed ? .medium : .semibold))
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .help(row.filename)
                        .accessibilityAddTraits(.isHeader)
                    metadata(palette)
                    if row.isActive {
                        RelayProgress(row: row, palette: palette)
                            .padding(.top, 3)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .contentShape(Rectangle())
            .onTapGesture(count: 2) {
                select()
                model.inspect(row.id)
            }
            .onTapGesture(perform: select)
            .accessibilityAddTraits(selected ? [.isSelected] : [])
            .accessibilityAction(named: Text("Select Download"), select)
            .accessibilityAction(named: Text("Show Download Details")) { model.inspect(row.id) }

            HStack(spacing: RelaySpace.tiny) {
                if let action = row.primaryAction {
                    Button(action.rawValue, systemImage: action.icon) { model.apply(action, to: row.id) }
                        .labelStyle(.iconOnly)
                        .buttonStyle(.borderless)
                        .imageScale(.large)
                        .frame(width: 30, height: 30)
                        .help(action.rawValue)
                        .disabled(!model.allowed(action, row: row))
                }
                Menu {
                    DownloadRowMenu(row: row, model: model)
                } label: {
                    Label("More actions", systemImage: "ellipsis")
                        .labelStyle(.iconOnly)
                        .frame(width: 27, height: 30)
                }
                .menuStyle(.borderlessButton)
                .menuIndicator(.hidden)
                .fixedSize()
                .help("More actions")
                .opacity(selected || hovering || row.state != .completed ? 1 : 0.68)
            }
        }
        .padding(.horizontal, RelaySpace.medium)
        .padding(.vertical, 13)
        .frame(minHeight: 66)
        .background(background, in: RoundedRectangle(cornerRadius: RelayRadius.row))
        .overlay {
            if selected {
                RoundedRectangle(cornerRadius: RelayRadius.row)
                    .strokeBorder(palette.accent.opacity(0.19), lineWidth: 1)
                    .allowsHitTesting(false)
            }
        }
        .onHover { hovering = $0 }
        .animation(reducedMotion ? nil : .easeOut(duration: 0.13), value: hovering)
        .contextMenu { DownloadRowMenu(row: row, model: model) }
    }

    private func metadata(_ palette: RelayPalette) -> some View {
        HStack(spacing: RelaySpace.small) {
            Label {
                Text(row.state.label)
            } icon: {
                Circle()
                    .fill(stateColor(palette))
                    .frame(width: 5, height: 5)
            }
            .foregroundStyle(stateColor(palette))
            .layoutPriority(1)
            if let size = row.sizeLabel {
                Text(size).foregroundStyle(.secondary).monospacedDigit()
            }
            if row.isActive, let rate = row.speedLabel {
                Text(rate).foregroundStyle(.secondary).monospacedDigit()
            }
            if row.isActive, let eta = row.etaLabel {
                Text("\(eta) left").foregroundStyle(.secondary)
            }
        }
        .font(.system(size: 11.5, weight: .medium))
        .lineLimit(1)
        .accessibilityElement(children: .combine)
    }

    private func stateColor(_ palette: RelayPalette) -> Color {
        if row.error != nil || row.warning != nil || row.state == .failed { return palette.caution }
        return row.isActive ? palette.accent : .secondary
    }
}

struct DownloadRowMenu: View {
    let row: QueueRow
    let model: AppModel

    var body: some View {
        Button("Show Details", systemImage: "info.circle") { model.inspect(row.id) }
        let actions = QueueAction.allCases.filter { $0.allowed(in: row) }
        if !actions.isEmpty {
            Divider()
            ForEach(actions) { action in
                Button(action.rawValue, systemImage: action.icon, role: action == .cancel ? .destructive : nil) {
                    model.apply(action, to: row.id)
                }
                .disabled(!model.allowed(action, row: row))
            }
        }
    }
}

private struct RelayProgress: View {
    let row: QueueRow
    let palette: RelayPalette
    @Environment(\.accessibilityReduceMotion) private var reducedMotion
    @RelayState private var crossing = false

    var body: some View {
        GeometryReader { geometry in
            Capsule().fill(palette.track)
                .overlay(alignment: .leading) {
                    if let fraction = row.fraction {
                        Capsule().fill(palette.accent)
                            .frame(width: geometry.size.width * fraction)
                            .animation(reducedMotion ? nil : .easeOut(duration: 0.18), value: fraction)
                    } else {
                        let segment = min(72, geometry.size.width / 3)
                        Capsule().fill(palette.accent.opacity(0.84))
                            .frame(width: segment)
                            .offset(x: reducedMotion ? 0 : crossing ? geometry.size.width - segment : 0)
                            .animation(reducedMotion ? nil : .easeInOut(duration: 1.15).repeatForever(autoreverses: true),
                                       value: crossing)
                            .onAppear { crossing = true }
                    }
                }
        }
        .frame(height: 3)
        .accessibilityLabel("Download progress")
        .accessibilityValue(row.fraction.map { $0.formatted(.percent.precision(.fractionLength(0))) } ?? "Size unknown")
    }
}

struct RelayFileIcon: View {
    let filename: String
    var size: CGFloat = 31
    @RelayState private var native: NSImage?

    private var suffix: String { (filename as NSString).pathExtension.lowercased() }

    var body: some View {
        Group {
            if let native {
                Image(nsImage: native).resizable().scaledToFit()
            } else {
                Image(systemName: "doc").font(.system(size: size * 0.72, weight: .light))
                    .foregroundStyle(.secondary)
            }
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
        .task(id: suffix) {
            let image = await RelayFileIcons.shared.icon(for: suffix)
            if !Task.isCancelled { native = image }
        }
    }
}

private actor RelayFileIcons {
    static let shared = RelayFileIcons()
    private let cache = NSCache<NSString, NSImage>()

    init() { cache.countLimit = 128 }

    func icon(for suffix: String) -> NSImage {
        let key = suffix as NSString
        if let icon = cache.object(forKey: key) { return icon }
        let type = UTType(filenameExtension: suffix) ?? .data
        let icon = NSWorkspace.shared.icon(for: type)
        cache.setObject(icon, forKey: key)
        return icon
    }
}
