import ActivityKit
import AppIntents
import DenreiKit
import SwiftUI
import WidgetKit

@main
struct DenreiWidgets: WidgetBundle {
    var body: some Widget {
        SessionActivityWidget()
        AttentionWidget()
    }
}

// MARK: Live Activity

/// A session's Live Activity: the agent, its name, its state and the time in it; Stop while
/// a turn runs. Never command text, paths, prompts or replies (docs/spec/08-notifications.md#content).
struct SessionActivityWidget: Widget {
    var body: some WidgetConfiguration {
        ActivityConfiguration(for: DenreiActivityAttributes.self) { context in
            LockScreenActivity(state: context.state, activity: context.activityID)
                .padding()
                .activityBackgroundTint(nil)
                .widgetURL(LiveActivityLinks.open(context.activityID))
        } dynamicIsland: { context in
            DynamicIsland {
                DynamicIslandExpandedRegion(.leading) {
                    AgentMark(agent: context.state.agent)
                }
                DynamicIslandExpandedRegion(.trailing) {
                    StateTime(state: context.state).font(.caption).monospacedDigit()
                }
                DynamicIslandExpandedRegion(.center) {
                    Text(ActivityText.name(context.state)).font(.headline).lineLimit(1)
                }
                DynamicIslandExpandedRegion(.bottom) {
                    HStack {
                        Text(ActivityText.state(context.state)).foregroundStyle(ActivityText.color(context.state))
                        if let detail = ActivityText.detail(context.state) {
                            Text(detail).foregroundStyle(.secondary).lineLimit(1)
                        }
                        Spacer()
                        StopButton(state: context.state, activity: context.activityID)
                    }
                    .font(.caption)
                }
            } compactLeading: {
                AgentMark(agent: context.state.agent)
            } compactTrailing: {
                if context.state.state == .needsYou {
                    Image(systemName: "exclamationmark.circle.fill").foregroundStyle(.orange)
                        .accessibilityLabel("Needs you")
                } else {
                    StateTime(state: context.state).monospacedDigit().frame(maxWidth: 48)
                }
            } minimal: {
                Image(systemName: context.state.state == .needsYou ? "exclamationmark.circle.fill" : "terminal")
                    .foregroundStyle(ActivityText.color(context.state))
                    .accessibilityLabel("\(ActivityText.name(context.state)): \(ActivityText.state(context.state))")
            }
            .widgetURL(LiveActivityLinks.open(context.activityID))
            .keylineTint(ActivityText.color(context.state))
        }
    }
}

struct LockScreenActivity: View {
    let state: LiveActivityContent
    let activity: String

    var body: some View {
        HStack(alignment: .center, spacing: 12) {
            AgentMark(agent: state.agent).font(.title2)
            VStack(alignment: .leading, spacing: 2) {
                Text(ActivityText.name(state)).font(.headline).lineLimit(1)
                HStack(spacing: 6) {
                    Text(ActivityText.state(state)).foregroundStyle(ActivityText.color(state))
                    StateTime(state: state).monospacedDigit()
                }
                .font(.subheadline)
                if let detail = ActivityText.detail(state) {
                    Text(detail).font(.caption).foregroundStyle(.secondary).lineLimit(1)
                }
            }
            Spacer()
            StopButton(state: state, activity: activity)
        }
    }
}

struct AgentMark: View {
    let agent: String

    var body: some View {
        Image(systemName: agent == "codex" ? "chevron.left.forwardslash.chevron.right" : "sparkle")
            .accessibilityLabel(ActivityText.agent(agent))
    }
}

/// The time in the state, drawn from `since`: it never needs a push.
struct StateTime: View {
    let state: LiveActivityContent

    var body: some View {
        if state.state == .ended {
            EmptyView()
        } else {
            Text(Date(timeIntervalSince1970: TimeInterval(state.since)), style: .timer)
        }
    }
}

/// Stop, while a turn runs: it stops the turn shown, without opening the app.
struct StopButton: View {
    let state: LiveActivityContent
    let activity: String

    var body: some View {
        if state.stoppable, let gen = state.gen {
            Button(intent: StopTurnIntent(activity: activity, gen: gen)) {
                Label("Stop", systemImage: "stop.fill")
            }
            .tint(.red)
        }
    }
}

enum ActivityText {
    static func agent(_ agent: String) -> String {
        agent == "codex" ? "Codex" : "Claude"
    }

    /// The session's label; without one, a neutral name.
    static func name(_ state: LiveActivityContent) -> String {
        if let label = state.label, !label.isEmpty { return label }
        return String(localized: "\(agent(state.agent)) session")
    }

    static func state(_ state: LiveActivityContent) -> String {
        switch state.state {
        case .running: String(localized: "Running")
        case .needsYou: String(localized: "Needs you")
        case .idle: String(localized: "Idle")
        case .ended: String(localized: "Ended")
        }
    }

    static func color(_ state: LiveActivityContent) -> Color {
        switch state.state {
        case .running: .blue
        case .needsYou: .orange
        case .idle: .green
        case .ended: .secondary
        }
    }

    /// The directory, and the tool running (Standard only).
    static func detail(_ state: LiveActivityContent) -> String? {
        let parts = [state.dir, state.tool].compactMap { $0 }.filter { !$0.isEmpty }
        return parts.isEmpty ? nil : parts.joined(separator: " · ")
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
                (host.id, s.id, s.label ?? "\(ActivityText.agent(s.agent)) · \(s.dir)")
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
        return LiveActivityLinks.session(host: first.host, session: first.session)
    }
}
