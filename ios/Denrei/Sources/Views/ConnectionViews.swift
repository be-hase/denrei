import DenreiKit
import SwiftUI

// How a Mac's connection shows (docs/spec/07-ios-app.md#macs). The app connects to every Mac by
// itself: the user is only asked once it gave up.

/// The Mac's icon, with the mark of its state.
struct HostIcon: View {
    let host: HostConnection

    var body: some View {
        Image(systemName: "laptopcomputer")
            .foregroundStyle(host.shown == .online ? Color.green : Color.secondary)
            .overlay(alignment: .bottomTrailing) {
                StateDot(host: host)
                    // The row's own background, so the ring reads as a gap, not as an outline
                    // (in dark mode the list's rows aren't black).
                    .background(Circle().fill(Color(.secondarySystemGroupedBackground)).padding(-2))
                    .offset(x: 4, y: 3)
            }
            .accessibilityHidden(true)
    }
}

/// For a local-only Mac linked to a hub: whether the app reaches it through the hub
/// (docs/spec/07-ios-app.md#macs).
struct HubLinkToggle: View {
    let host: HostConnection
    @Environment(AppModel.self) private var model

    var body: some View {
        if let hub = model.hub(for: host, ignoringSwitch: true) {
            Toggle(
                "Reach Through \(hub.shownName)",
                isOn: Binding(get: { !host.host.hubLinkOff }, set: { host.setHubLink(on: $0) }))
        }
    }
}

/// What a Mac's card, its page and the list of sessions say of its connection: the state
/// in a few words (`title`), and what goes with it (`detail`): which side to update, how far
/// connecting has got, or why the last try failed.
enum ConnectionText {
    static func title(_ host: HostConnection) -> String {
        switch host.shown {
        case .online:
            switch host.path {
            case .internet? where host.throughHub != nil:
                String(localized: "Connected · Through \(host.throughHub ?? "")")
            case .internet?: String(localized: "Connected · Internet")
            case .local?: String(localized: "Connected · Local Network")
            case nil: String(localized: "Connected")
            }
        case .connecting: String(localized: "Connecting…")
        case .failed, .offline: String(localized: "Not Connected")
        }
    }

    static func detail(_ host: HostConnection) -> String? {
        // Which side to update, also while it tries again.
        if let side = host.outdated, host.shown != .online, host.shown != .offline { return host.update(side) }
        switch host.shown {
        case .connecting: return host.note
        case .failed(let why): return why
        case .offline: return host.host.localOnly ? String(localized: "Local network only") : nil
        case .online: return nil
        }
    }
}

/// Under the title of the list: how one Mac is connected, or how many of several are. A navigation
/// subtitle shows neither a symbol nor a colour.
struct ConnectionSubtitle {
    static func text(_ hosts: [HostConnection]) -> Text {
        if hosts.count == 1 { return Text(ConnectionText.title(hosts[0])) }
        let online = hosts.count { $0.state == .online }, away = hosts.count(where: \.away)
        var parts: [String] = []
        if online > 0 { parts.append(String(localized: "\(online) connected")) }
        if hosts.count > online + away { parts.append(String(localized: "\(hosts.count - online - away) connecting")) }
        if away > 0 { parts.append(String(localized: "\(away) not connected")) }
        return Text(verbatim: parts.joined(separator: " · "))
    }
}

/// The mark of a Mac's state, the same everywhere: a green dot online, a blue ring that turns while
/// connecting, a grey ring otherwise.
struct StateDot: View {
    let host: HostConnection
    /// It stands on the accent colour, where the blue wouldn't show.
    var onAccent = false

    var body: some View {
        Group {
            if host.shown == .connecting {
                TurningRing(color: onAccent ? .white : .accentColor, line: 1.75)
            } else if host.away {
                Circle().strokeBorder(.secondary, lineWidth: 1.5).padding(1)
            } else {
                Circle().fill(Color.green).padding(1)
            }
        }
        .frame(width: 10, height: 10)
        .accessibilityHidden(true)
    }
}

/// What is under way: a ring that turns.
struct TurningRing: View {
    var color = Color.accentColor
    var line = 2.0
    /// Doesn't turn.
    var still = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private static let turn = 1.2

    var body: some View {
        let stands = still || reduceMotion
        ZStack {
            Circle().inset(by: line / 2).stroke(color.opacity(0.3), lineWidth: line)
            // By the clock. An animation that repeats forever takes in what else changes as it starts,
            // and stays below the next one: after the Mac was away, the ring changed its colour and
            // speed as it turned.
            TimelineView(.animation(paused: stands)) { context in
                let turned = (context.date.timeIntervalSinceReferenceDate / Self.turn).truncatingRemainder(dividingBy: 1)
                Circle().inset(by: line / 2).trim(from: 0, to: 0.3)
                    .stroke(color, style: StrokeStyle(lineWidth: line, lineCap: .round))
                    .rotationEffect(.degrees(stands ? 0 : 360 * turned))
            }
        }
    }
}

/// On a Mac's page, and above its sessions, while it isn't online: how far connecting has got and
/// for how long, or why the last try failed, with a way to try again.
struct ConnectionCard: View {
    let host: HostConnection
    /// Names the Mac: where the screen doesn't.
    var named = false
    /// The sessions seen before are below it.
    var showsSessions = false
    /// Draws where the last try failed: on the Mac's page.
    var showsRoute = false
    @Environment(AppModel.self) private var model

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 10) {
                icon
                Text(title).font(.headline)
                Spacer()
                if host.shown == .connecting, let since = host.connectingSince {
                    Text(since, style: .timer)
                        .font(.subheadline.monospacedDigit())
                        .foregroundStyle(.secondary)
                        .accessibilityLabel("Time connecting")
                }
            }
            if host.shown == .connecting, let progress = host.progress {
                ConnectionSteps(progress: progress, hub: host.triedHub)
            }
            if showsRoute, let route = host.route {
                RouteView(route: route, mac: host.hostName).padding(.top, 6)
            }
            if let detail {
                Text(detail).font(.subheadline).foregroundStyle(.secondary)
            }
            if showsSessions, host.away {
                Text("These are its sessions as this device last saw them.").font(.subheadline).foregroundStyle(.secondary)
            }
            if host.host.localOnly {
                Label(
                    "This Mac uses the local network only. Join its Wi-Fi, or share this iPhone's connection with it.",
                    systemImage: "wifi"
                )
                .font(.footnote)
                .foregroundStyle(.secondary)
            }
            if case .failed = host.shown {
                Button("Try Again") { model.connect(host.id) }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
            }
        }
        .padding(.vertical, 4)
    }

    private var title: String {
        if host.shown == .connecting { return String(localized: "Connecting…") }
        return named ? String(localized: "Not connected to \(host.hostName)") : String(localized: "Not Connected")
    }

    @ViewBuilder private var icon: some View {
        switch host.shown {
        case .connecting: ProgressView()
        case .failed:
            Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.red)
        case .offline, .online:
            Image(systemName: "bolt.horizontal.circle").foregroundStyle(.secondary)
        }
    }

    private var detail: String? {
        if let side = host.outdated, host.shown != .offline { return host.update(side) }
        switch host.shown {
        case .connecting: return host.note ?? String(localized: "Looking for the Mac…")
        case .failed(let why): return why
        case .offline, .online: return nil
        }
    }
}

/// An internet attempt's steps: the offer goes to the Mac, the Mac answers, and the two
/// sides connect directly.
private struct ConnectionSteps: View {
    let progress: InternetProgress
    /// The hub the internet path goes through: the one asked, and the one that answers.
    let hub: String?

    /// The step under way.
    private var current: Int {
        switch progress {
        case .offered, .noAnswerYet: 0
        case .answered: 2
        }
    }

    var body: some View {
        let steps = if let hub {
            [String(localized: "Ask \(hub)"), String(localized: "\(hub) answers"), String(localized: "Connect through \(hub)")]
        } else {
            [String(localized: "Ask the Mac"), String(localized: "The Mac answers"), String(localized: "Connect directly")]
        }
        HStack(alignment: .top, spacing: 0) {
            ForEach(steps.indices, id: \.self) { i in
                VStack(spacing: 4) {
                    mark(i)
                    Text(steps[i])
                        .font(.caption2)
                        .foregroundStyle(i <= current ? .primary : .secondary)
                        .multilineTextAlignment(.center)
                }
                .frame(maxWidth: .infinity)
                .accessibilityElement(children: .combine)
                .accessibilityValue(i < current ? String(localized: "Done") : i == current ? String(localized: "Under way") : "")
            }
        }
    }

    @ViewBuilder private func mark(_ i: Int) -> some View {
        if i < current {
            Image(systemName: "checkmark.circle.fill").foregroundStyle(.green)
        } else if i == current {
            Image(systemName: "circle.dotted.circle")
                .foregroundStyle(progress == .noAnswerYet ? Color.attentionMark : .accentColor)
                .symbolEffect(.pulse)
        } else {
            Image(systemName: "circle").foregroundStyle(.secondary)
        }
    }
}
