import DenreiKit
import SwiftUI

// How a Mac's connection shows, and the user's say over it (docs/spec/07-ios-app.md#hosts):
// whether the app keeps a Mac connected is the user's, so each place that shows the state
// also offers to change it.

extension HostConnection.State {
    /// Green online, orange while connecting, red after a failed try, grey otherwise.
    var tint: Color {
        switch self {
        case .online: .green
        case .connecting: .orange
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
                    .background(Circle().fill(Color(.systemBackground)).padding(-2))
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

/// The same, as a small button at the end of the Mac's row.
struct RowConnectionButton: View {
    let host: HostConnection
    @Environment(AppModel.self) private var model

    var body: some View {
        Group {
            if model.connects(host) {
                Button("Close Connection") { model.closeConnection(host.id) }
                    .tint(.secondary)
            } else {
                Button("Connect") { model.connect(host.id) }
                    .tint(.green)
            }
        }
        .buttonStyle(.bordered)
        .buttonBorderShape(.capsule)
        .controlSize(.small)
        .font(.caption.weight(.semibold))
    }
}

/// The toolbar's: the state at a glance, by the symbol's shape (the toolbar draws it in one
/// colour), and a menu that says it and changes it.
struct ConnectionMenu: View {
    let host: HostConnection

    var body: some View {
        Menu {
            Section(StateLabel.text(host)) {
                ConnectionButton(host: host)
            }
        } label: {
            Label {
                Text("Connection")
            } icon: {
                switch host.state {
                case .online: Image(systemName: "checkmark.circle")
                case .connecting:
                    Image(systemName: "arrow.triangle.2.circlepath")
                        .symbolEffect(.rotate, options: .repeat(.continuous))
                case .failed: Image(systemName: "exclamationmark.triangle")
                case .offline: Image(systemName: "bolt.horizontal.circle")
                }
            }
        }
        .accessibilityValue(StateLabel.text(host))
    }
}

/// Under the Mac's name: a dot in the state's colour, and the state, short.
struct ConnectionSubtitle {
    static func text(_ host: HostConnection) -> Text {
        let dot = Text(Image(systemName: "circle.fill")).foregroundStyle(host.state.tint)
        let state = switch host.state {
        case .online:
            switch host.path {
            case .internet? where host.throughHub != nil:
                String(localized: "Connected through \(host.throughHub ?? "")")
            case .internet?: String(localized: "Online · internet")
            case .local?: String(localized: "Online · local network")
            case nil: String(localized: "Online")
            }
        case .connecting: String(localized: "Connecting…")
        case .failed, .offline: String(localized: "Not connected")
        }
        return Text("\(dot) \(state)")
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
        host.state == .connecting ? String(localized: "Connecting…") : String(localized: "Not connected")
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
            case .failed where model.connects(host):
                Button("Try Now", systemImage: "arrow.clockwise") { model.connect(host.id) }
                    .buttonStyle(.borderedProminent)
                Button("Close Connection") { model.closeConnection(host.id) }
                    .buttonStyle(.bordered)
            case .connecting where model.connects(host):
                Button("Close Connection") { model.closeConnection(host.id) }
                    .buttonStyle(.bordered)
            case .online:
                EmptyView()
            default:
                Button("Connect", systemImage: "bolt.horizontal.circle.fill") { model.connect(host.id) }
                    .buttonStyle(.borderedProminent)
                    .tint(.green)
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
                .foregroundStyle(progress == .noAnswerYet ? .orange : .accentColor)
                .symbolEffect(.pulse)
        } else {
            Image(systemName: "circle").foregroundStyle(.secondary)
        }
    }
}
