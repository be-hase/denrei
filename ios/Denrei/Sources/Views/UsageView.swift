import SwiftUI

/// How much of a Mac is in use, on its page (docs/spec/07-ios-app.md#macs): the CPU and the memory
/// over the last two minutes, and how full the disk and the battery are.
struct UsageSection: View {
    let usage: UsageHistory
    @ScaledMetric(relativeTo: .caption2) private var height = 48.0

    var body: some View {
        if let now = usage.latest {
            Section("Usage") {
                row("CPU", percent: now.cpu) { UsageGraph(points: usage.cpu).frame(height: height) }
                row("Memory", percent: now.memory.percent, detail: now.memory.of) { UsageGraph(points: usage.memory).frame(height: height) }
                if let disk = now.disk {
                    row("Disk", percent: disk.percent, detail: String(localized: "\(disk.free) free")) {
                        UsageBar(percent: disk.percent, room: disk.room).padding(.bottom, 4)
                    }
                }
                if let battery = now.battery {
                    row("Battery", percent: battery.percent, detail: power(battery)) {
                        UsageBar(percent: battery.percent, room: battery.room).padding(.bottom, 4)
                    }
                }
            }
        }
    }

    private func power(_ battery: MacUsage.Battery) -> String? {
        switch battery.power {
        case .charging: String(localized: "Charging")
        case .pluggedIn: String(localized: "Plugged in")
        case .battery: nil
        }
    }

    private func row(_ title: LocalizedStringKey, percent: Int?, detail: String? = nil, @ViewBuilder drawing: () -> some View) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            ViewThatFits(in: .horizontal) {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text(title)
                    Spacer(minLength: 12)
                    values(percent, detail)
                }
                VStack(alignment: .leading, spacing: 2) {
                    Text(title)
                    values(percent, detail)
                }
            }
            drawing()
        }
        .padding(.vertical, 4)
        .accessibilityElement(children: .combine)
    }

    @ViewBuilder private func values(_ percent: Int?, _ detail: String?) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            if let detail { Text(verbatim: detail).font(.footnote).foregroundStyle(.secondary) }
            Text(verbatim: percent.map { "\($0)%" } ?? "–").fontWeight(.semibold)
        }
        .monospacedDigit()
    }
}

/// Percentages over the last two minutes, the latest at the right edge.
private struct UsageGraph: View {
    let points: [UsageHistory.Point]

    var body: some View {
        Canvas { context, size in
            // The lines of 0, 50 and 100 %, half a point in for all of each to show.
            let (top, bottom) = (0.5, size.height - 0.5)
            for y in [top, (top + bottom) / 2, bottom] {
                context.stroke(Path { $0.move(to: CGPoint(x: 0, y: y)); $0.addLine(to: CGPoint(x: size.width, y: y)) }, with: .color(Color(.separator)), lineWidth: 0.5)
            }
            guard let last = points.last else { return }
            let places = points.map { point in
                CGPoint(x: size.width * (1 - last.at.timeIntervalSince(point.at) / UsageHistory.span),
                        y: bottom - (bottom - top) * Double(point.percent) / 100)
            }
            let line = Path { $0.addLines(places) }
            var area = line
            area.addLine(to: CGPoint(x: places[places.count - 1].x, y: bottom))
            area.addLine(to: CGPoint(x: places[0].x, y: bottom))
            context.fill(area, with: .linearGradient(
                Gradient(colors: [.accentColor.opacity(0.35), .accentColor.opacity(0.04)]),
                startPoint: .zero, endPoint: CGPoint(x: 0, y: size.height)))
            context.stroke(line, with: .color(.accentColor), style: StrokeStyle(lineWidth: 2, lineCap: .round, lineJoin: .round))
        }
        .clipped()
        .accessibilityHidden(true)
    }
}

/// How full a disk or a battery is.
private struct UsageBar: View {
    let percent: Int
    let room: MacUsage.Room

    var body: some View {
        Capsule().fill(Color(.tertiarySystemFill))
            .overlay(alignment: .leading) {
                GeometryReader { place in
                    Capsule().fill(color)
                        .frame(width: max(place.size.height, place.size.width * Double(percent) / 100))
                }
            }
            .frame(height: 8)
            .accessibilityHidden(true)
    }

    private var color: Color {
        switch room {
        case .enough: .accentColor
        case .low: .attentionMark
        case .veryLow: .red
        }
    }
}
