import DenreiKit
import SwiftUI

// How a Mac's connection shows, and the user's say over it (docs/spec/07-ios-app.md#hosts):
// whether the app keeps a Mac connected is the user's, so each place that shows the state
// also offers to change it.

extension HostConnection.State {
    /// Green online, blue while connecting, red after a failed try, grey otherwise.
    var tint: Color {
        switch self {
        case .online: .green
        case .connecting: .accentColor
        case .failed: .red
        case .offline: .secondary
        }
    }
}

/// The Mac's icon, with a dot in its state's colour that pulses while connecting.
struct HostIcon: View {
    let host: HostConnection

    var body: some View {
        Image(systemName: "laptopcomputer")
            .foregroundStyle(host.state == .online ? Color.green : Color.secondary)
            .overlay(alignment: .bottomTrailing) {
                Image(systemName: "circle.fill")
                    .font(.system(size: 9))
                    .foregroundStyle(host.state.tint)
                    .symbolEffect(.pulse, isActive: host.state == .connecting)
                    // The row's own background, so the ring reads as a gap, not as an outline
                    // (in dark mode the list's rows aren't black).
                    .background(Circle().fill(Color(.secondarySystemGroupedBackground)).padding(-2))
                    .offset(x: 4, y: 3)
            }
            .accessibilityHidden(true)
    }
}

/// Connects to a Mac, or closes its connection, as a menu item or a swipe action. It offers
/// what the user asked for, not the state: a kept Mac trying again can be closed, and a closed
/// one connected for what was sent to it can be kept.
struct ConnectionButton: View {
    let host: HostConnection
    @Environment(AppModel.self) private var model

    var body: some View {
        if model.connects(host) {
            Button("Close Connection", systemImage: "xmark.circle") { model.closeConnection(host.id) }
        } else {
            Button("Connect", systemImage: "bolt.horizontal.circle.fill") { model.connect(host.id) }
        }
    }
}

/// In the row's menu, for a local-only Mac linked to a hub: whether the app reaches it through
/// the hub (docs/spec/07-ios-app.md#hosts).
struct HubLinkToggle: View {
    let host: HostConnection
    @Environment(AppModel.self) private var model

    var body: some View {
        if let hub = model.hub(for: host, ignoringSwitch: true) {
            Toggle(
                "Reach Through \(hub.name)",
                isOn: Binding(get: { !host.host.hubLinkOff }, set: { host.setHubLink(on: $0) }))
        }
    }
}

/// The same, as a small button at the end of the Mac's row: a verb, never in a state's colour,
/// since the icon's dot and the subtitle say the state; none for a connected Mac the user
/// closed.
struct RowConnectionButton: View {
    let host: HostConnection
    @Environment(AppModel.self) private var model

    var body: some View {
        Group {
            if model.connects(host) {
                // Shaped like Connect, but gray: a tap target of its own in the row, so a near
                // miss opens the Mac rather than closing its connection, or the other way round.
                Button("Close Connection") { model.closeConnection(host.id) }
                    .buttonStyle(.bordered)
                    .buttonBorderShape(.capsule)
                    .controlSize(.small)
                    .tint(.gray)
            } else if host.state == .online {
                // Connected for something sent to it, after the user closed it: "Connect" next
                // to "Connected" would read as a contradiction. The row's menu still keeps it.
                EmptyView()
            } else {
                Button("Connect") { model.connect(host.id) }
                    .buttonStyle(.bordered)
                    .buttonBorderShape(.capsule)
                    .controlSize(.small)
            }
        }
        .font(.caption.weight(.semibold))
    }
}

/// What the Mac's row, its sessions' subtitle and its menus say of its connection: the state
/// in a few words (`title`), and what goes with it (`detail`): which side to update, how far
/// connecting has got, or why the last try failed.
enum ConnectionText {
    static func title(_ host: HostConnection) -> String {
        switch host.state {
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

    /// `closed`: the user closed the connection (`AppModel.closed`).
    static func detail(_ host: HostConnection, closed: Bool) -> String? {
        // Which side to update, also while it tries again.
        if let side = host.outdated, host.state != .online, host.state != .offline { return host.update(side) }
        switch host.state {
        case .connecting: return host.note
        case .failed(let why): return why
        case .offline:
            // Why it isn't connected, when that isn't a failed try: the user's doing, or a
            // Mac reached on its own network only.
            if closed { return String(localized: "You closed the connection") }
            if host.host.localOnly { return String(localized: "Local network only") }
            return nil
        case .online: return nil
        }
    }

    /// Both, for a menu's header or an accessibility value.
    static func full(_ host: HostConnection, closed: Bool) -> String {
        guard let detail = detail(host, closed: closed) else { return title(host) }
        let title = title(host)
        return String(localized: "\(title): \(detail)", comment: "A Mac's connection state, then what goes with it")
    }
}

/// Under the Mac's name: the state, short. A navigation subtitle shows neither a symbol nor a
/// colour, so it has no dot: a grey one would say nothing.
struct ConnectionSubtitle {
    static func text(_ host: HostConnection) -> Text {
        Text(ConnectionText.title(host))
    }
}

/// Above the Mac's sessions while it isn't online: how far connecting has got and for how
/// long, why the last try failed, and what the user can do about it.
struct ConnectionCard: View {
    let host: HostConnection
    @Environment(AppModel.self) private var model

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 10) {
                icon
                Text(title).font(.headline)
                Spacer()
                if let since = host.connectingSince {
                    Text(since, style: .timer)
                        .font(.subheadline.monospacedDigit())
                        .foregroundStyle(.secondary)
                        .accessibilityLabel("Time connecting")
                }
            }
            if host.state == .connecting, let progress = host.progress {
                ConnectionSteps(progress: progress, hub: host.triedHub)
            }
            if let detail {
                Text(detail).font(.subheadline).foregroundStyle(.secondary)
            }
            if host.host.localOnly {
                Label(
                    "This Mac uses the local network only. Join its Wi-Fi, or share this iPhone's connection with it.",
                    systemImage: "wifi"
                )
                .font(.footnote)
                .foregroundStyle(.secondary)
            }
            buttons
        }
        .padding(.vertical, 4)
    }

    private var title: String {
        host.state == .connecting ? String(localized: "Connecting…") : String(localized: "Not Connected")
    }

    @ViewBuilder private var icon: some View {
        switch host.state {
        case .connecting: ProgressView()
        case .failed:
            Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.red)
        case .offline, .online:
            Image(systemName: "bolt.horizontal.circle").foregroundStyle(.secondary)
        }
    }

    private var detail: String? {
        if let side = host.outdated, host.state != .offline { return host.update(side) }
        switch host.state {
        case .connecting: return host.note ?? String(localized: "Looking for the Mac…")
        case .failed(let why): return why
        case .offline:
            return model.closed.contains(host.id) ? String(localized: "You closed the connection to this Mac.") : nil
        case .online: return nil
        }
    }

    @ViewBuilder private var buttons: some View {
        HStack {
            switch host.state {
            // Text only on a prominent button: a filled symbol takes the button's own colour
            // and shows as a gap. Close Connection is grey, as in the Mac's row.
            case .failed where model.connects(host):
                Button("Try Now") { model.connect(host.id) }
                    .buttonStyle(.borderedProminent)
                Button("Close Connection") { model.closeConnection(host.id) }
                    .buttonStyle(.bordered)
                    .tint(.gray)
            case .connecting where model.connects(host):
                Button("Close Connection") { model.closeConnection(host.id) }
                    .buttonStyle(.bordered)
                    .tint(.gray)
            case .online:
                EmptyView()
            default:
                Button("Connect") { model.connect(host.id) }
                    .buttonStyle(.borderedProminent)
            }
        }
        .controlSize(.small)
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
