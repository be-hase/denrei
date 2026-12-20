import DenreiKit
import SwiftUI
import WidgetKit

@main
struct DenreiWidgets: WidgetBundle {
    var body: some Widget {
        AttentionWidget()
    }
}

// MARK: Attention widget

/// How many sessions need you, as the app last saw them.
struct AttentionWidget: Widget {
    var body: some WidgetConfiguration {
        StaticConfiguration(kind: "Attention", provider: AttentionProvider()) { entry in
            AttentionView(entry: entry)
                .containerBackground(.fill.tertiary, for: .widget)
        }
        .configurationDisplayName("Needs You")
        .description("Sessions waiting for you, as denrei last saw them.")
        .supportedFamilies([.systemSmall, .accessoryCircular, .accessoryRectangular])
    }
}

struct AttentionEntry: TimelineEntry {
    var date: Date
    var count: Int
    /// The first session that needs you: its host, id and name.
    var first: (host: String, session: String, name: String)?
    /// When the app last saw the sessions.
    var seen: Date?
    /// What the app last saw could be read (unlocked since the phone started, and written
    /// at least once).
    var available = true
}

struct AttentionProvider: TimelineProvider {
    func placeholder(in context: Context) -> AttentionEntry {
        AttentionEntry(date: .now, count: 1, first: nil, seen: nil)
    }

    func getSnapshot(in context: Context, completion: @escaping (AttentionEntry) -> Void) {
        completion(Self.entry())
    }

    func getTimeline(in context: Context, completion: @escaping (Timeline<AttentionEntry>) -> Void) {
        // The app reloads it when what it saw changes; one that couldn't be read is read
        // again later.
        let entry = Self.entry()
        completion(Timeline(entries: [entry], policy: entry.available ? .never : .after(.now.addingTimeInterval(15 * 60))))
    }

    static func entry() -> AttentionEntry {
        guard let shared = SharedFile<SharedSessions>(url: SharedPaths.attention).read() else {
            return AttentionEntry(date: .now, count: 0, first: nil, seen: nil, available: false)
        }
        let first = shared.hosts.lazy.flatMap { host in host.sessions.lazy.map { (host, $0) } }
            .first { $0.1.needsYou }
            .map { host, s in
                (host.id, s.id, s.label ?? "\(s.agent == "codex" ? "Codex" : "Claude") · \(s.dir)")
            }
        return AttentionEntry(
            date: .now, count: shared.needingYou, first: first,
            seen: Date(timeIntervalSince1970: TimeInterval(shared.updated) / 1000))
    }
}

struct AttentionView: View {
    let entry: AttentionEntry
    @Environment(\.widgetFamily) private var family

    var body: some View {
        if !entry.available {
            VStack(alignment: .leading, spacing: 4) {
                Label("Unavailable", systemImage: "questionmark.circle").font(.caption).foregroundStyle(.secondary)
                if family != .accessoryCircular {
                    Text("Open denrei to update.").font(.caption)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        } else {
            counts
        }
    }

    @ViewBuilder private var counts: some View {
        switch family {
        case .accessoryCircular:
            Gauge(value: Double(min(entry.count, 9)), in: 0...9) {
                Image(systemName: "terminal")
            } currentValueLabel: {
                Text("\(entry.count)")
            }
            .gaugeStyle(.accessoryCircular)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel("\(entry.count) sessions need you")
            .widgetURL(link)
        default:
            VStack(alignment: .leading, spacing: 4) {
                Label(entry.count == 0 ? "All clear" : "Needs you", systemImage: entry.count == 0 ? "checkmark.circle" : "exclamationmark.circle.fill")
                    .font(.caption).foregroundStyle(entry.count == 0 ? .green : .orange)
                Text("\(entry.count)").font(.system(size: 34, weight: .semibold)).monospacedDigit()
                if let first = entry.first {
                    Text(first.name).font(.caption).lineLimit(1)
                }
                if let seen = entry.seen, family == .systemSmall {
                    Text(seen, style: .relative).font(.caption2).foregroundStyle(.secondary)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            .widgetURL(link)
        }
    }

    private var link: URL? {
        guard entry.count == 1, let first = entry.first else { return nil }
        return SessionLinks.url(host: first.host, session: first.session)
    }
}
