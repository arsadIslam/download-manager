import Charts
import SwiftUI

struct DownloadInspector: View {
    @Environment(\.dismiss) private var dismiss
    @Environment(\.colorScheme) private var scheme
    @Bindable var model: AppModel

    var body: some View {
        let palette = RelayPalette(scheme)
        if let row = model.inspectedRow {
            VStack(alignment: .leading, spacing: 0) {
                HStack(spacing: RelaySpace.medium) {
                    RelayFileIcon(filename: row.filename, size: 38)
                    VStack(alignment: .leading, spacing: RelaySpace.tiny) {
                        Text(row.filename)
                            .font(.system(size: 18, weight: .semibold))
                            .lineLimit(1)
                            .truncationMode(.middle)
                            .help(row.filename)
                            .accessibilityAddTraits(.isHeader)
                        Text(row.state.label)
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(row.isActive ? palette.accent : .secondary)
                    }
                    Spacer()
                    Button("Close Inspector", systemImage: "xmark") { dismiss() }
                        .labelStyle(.iconOnly)
                        .buttonStyle(.borderless)
                        .keyboardShortcut(.cancelAction)
                }
                .padding(RelaySpace.section)
                Divider()
                ScrollView {
                    VStack(alignment: .leading, spacing: RelaySpace.related) {
                        speedChart(row, palette)
                        Divider()
                        Grid(alignment: .leading, horizontalSpacing: RelaySpace.section, verticalSpacing: 7) {
                            GridRow {
                                metric("Received", displayBytes(row.received))
                                metric("Written", displayBytes(row.written))
                                metric("Durable", displayBytes(row.durable))
                            }
                            GridRow {
                                metric("Total", row.total.map(displayBytes) ?? "Unknown")
                                if let eta = row.etaLabel { metric("Remaining", eta) }
                            }
                        }
                        Divider()
                        detail("Integrity", row.integrityLabel)
                        if let retry = row.retryLabel { detail("Retry", retry) }
                        detail("Destination", row.destination ?? "Destination cannot be displayed")
                        if let issue = model.notice ?? row.matchesIssue {
                            Label(issue, systemImage: "exclamationmark.circle")
                                .foregroundStyle(palette.caution)
                                .font(.callout)
                        }
                    }
                    .padding(.horizontal, RelaySpace.section)
                    .padding(.vertical, RelaySpace.related)
                }
                Divider()
                HStack {
                    ForEach(QueueAction.allCases.filter { $0.allowed(in: row) }) { action in
                        Button(action.rawValue, systemImage: action.icon, role: action == .cancel ? .destructive : nil) {
                            model.apply(action, to: row.id)
                        }
                        .disabled(!model.allowed(action, row: row))
                    }
                    Spacer()
                    Button("Done") { dismiss() }.buttonStyle(RelayPrimaryButton())
                        .keyboardShortcut(.defaultAction)
                }
                .padding(.horizontal, RelaySpace.section)
                .padding(.vertical, RelaySpace.medium)
            }
            .frame(width: 520, height: 556)
            .background(.regularMaterial)
            .tint(palette.accent)
        }
    }

    private func speedChart(_ row: QueueRow, _ palette: RelayPalette) -> some View {
        VStack(alignment: .leading, spacing: RelaySpace.small) {
            HStack {
                Text("Transfer speed").font(.system(size: 13, weight: .semibold))
                Spacer()
                if let speed = row.speedLabel {
                    Text(speed).font(.system(size: 12, weight: .medium)).monospacedDigit()
                        .foregroundStyle(palette.accent)
                }
            }
            let samples = model.speedHistory.samples
            if samples.isEmpty {
                Text(row.isActive ? "Waiting for a speed sample." : "No speed samples in this inspection.")
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, minHeight: 72, alignment: .leading)
            } else {
                Chart(samples) { sample in
                    LineMark(x: .value("Sample", sample.id), y: .value("Bytes per second", sample.rate),
                             series: .value("Transfer segment", sample.segment))
                        .lineStyle(StrokeStyle(lineWidth: 1.7, lineCap: .round))
                        .foregroundStyle(palette.accent)
                    PointMark(x: .value("Sample", sample.id), y: .value("Bytes per second", sample.rate))
                        .symbolSize(9)
                        .foregroundStyle(palette.accent)
                }
                .chartLegend(.hidden)
                .chartYAxis {
                    AxisMarks(position: .leading, values: .automatic(desiredCount: 3)) { tick in
                        AxisGridLine(stroke: StrokeStyle(lineWidth: 0.5))
                        if let rate = tick.as(Double.self), rate >= 0, rate < Double(UInt64.max) {
                            AxisValueLabel { Text(displayRate(rate)).monospacedDigit().font(.caption2) }
                        }
                    }
                }
                .chartXAxis {
                    AxisMarks(values: .automatic(desiredCount: 3)) { tick in
                        if let time = tick.as(Date.self) {
                            AxisValueLabel { Text(time.formatted(.dateTime.minute().second())).font(.caption2) }
                        }
                    }
                }
                .frame(height: 112)
                .accessibilityLabel("Measured transfer speed")
            }
        }
    }

    private func metric(_ label: String, _ value: String) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(label).font(.caption).foregroundStyle(.secondary)
            Text(value).font(.system(size: 13, weight: .medium)).monospacedDigit()
        }
        .frame(minWidth: 100, alignment: .leading)
        .accessibilityElement(children: .combine)
    }

    private func detail(_ label: String, _ value: String) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(label).font(.caption).foregroundStyle(.secondary)
            Text(value).font(.callout).textSelection(.enabled)
                .lineLimit(label == "Destination" ? 2 : nil)
                .truncationMode(.middle)
                .help(value)
        }
        .accessibilityElement(children: .combine)
    }
}
