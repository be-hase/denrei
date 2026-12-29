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
        .description("Sessions waiting for you, as Denrei last saw them.")
        .supportedFamilies([.systemSmall, .accessoryCircular, .accessoryRectangular])
    }
}

struct AttentionEntry: TimelineEntry {
    var date: Date
    var count: Int
    /// The first session that needs you: its host, id and, on the Home Screen, name.
    var first: SharedAttention.First?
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
        completion(Self.entry(for: context.family))
    }

    func getTimeline(in context: Context, completion: @escaping (Timeline<AttentionEntry>) -> Void) {
        // The app reloads it when what it saw changes; one that couldn't be read is read
        // again later.
        let entry = Self.entry(for: context.family)
        completion(Timeline(entries: [entry], policy: entry.available ? .never : .after(.now.addingTimeInterval(15 * 60))))
    }

    static func entry(for family: WidgetFamily) -> AttentionEntry {
        guard var shared = SharedFile<SharedAttention>(url: SharedPaths.attention).read() else {
            return AttentionEntry(date: .now, count: 0, first: nil, seen: nil, available: false)
        }
        // Only the Home Screen's shows a name, which may be words of the conversation.
        if family != .systemSmall { shared = shared.onLockScreen }
        return AttentionEntry(
            date: .now, count: shared.count, first: shared.first,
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
                    Text("Open Denrei to update.").font(.caption)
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
                Group {
                    if entry.count == 0 {
                        Label("All clear", systemImage: "checkmark.circle").foregroundStyle(.green)
                    } else {
                        // The mark alone has the color.
                        Label { Text("Needs you") } icon: { Image(systemName: "exclamationmark.circle.fill").foregroundStyle(Color.attentionMark) }
                    }
                }
                .font(.caption)
                Text("\(entry.count)").font(.system(size: 34, weight: .semibold)).monospacedDigit()
                if let name = entry.first?.name {
                    // The system can hide it where a locked device shows this widget (Today View).
                    Text(name).font(.caption).lineLimit(1).privacySensitive()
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
