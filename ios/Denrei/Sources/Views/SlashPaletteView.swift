import DenreiKit
import SwiftUI

/// Above the composer while a command's name is typed after `/`: the session's commands that
/// match, by section (docs/spec/07-ios-app.md#composer). Choosing one doesn't send.
struct SlashPaletteView: View {
    let session: SessionModel
    let host: HostConnection
    /// What is typed after the `/`.
    let query: String
    let choose: (SlashCommand) -> Void
    @Environment(\.displayScale) private var scale
    @Environment(\.dynamicTypeSize) private var typeSize
    @ScaledMetric(relativeTo: .body) private var rowHeight: CGFloat = 56

    private var agent: Agent { session.summary.agent }

    var body: some View {
        let sections = SlashPalette.sections(session.paletteCommands, query: query, agent: agent)
        let note = self.note
        let count = sections.reduce(0) { $0 + $1.1.count }
        Group {
            if count > 0 {
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 0, pinnedViews: []) {
                        ForEach(sections, id: \.0) { section, rows in
                            Text(section.title)
                                .font(.footnote.weight(.semibold))
                                .foregroundStyle(.secondary)
                                .padding(.horizontal, 14)
                                .padding(.top, 10)
                                .padding(.bottom, 2)
                                .accessibilityAddTraits(.isHeader)
                            ForEach(rows) { command in
                                row(command)
                            }
                        }
                        // The app's own are listed meanwhile: what of the session's isn't.
                        if let note {
                            noteView(note)
                                .font(.footnote)
                                .foregroundStyle(.secondary)
                                .padding(.horizontal, 14)
                                .padding(.vertical, 10)
                        }
                    }
                    .padding(.bottom, 6)
                }
                // About four and a half rows: the half shows there is more.
                .frame(maxHeight: typeSize.isAccessibilitySize ? 300 : rowHeight * 4.5)
                .fixedSize(horizontal: false, vertical: count + (note == nil ? 0 : 1) <= 3)
                .scrollBounceBehavior(.basedOnSize)
            } else {
                Group {
                    if let note { noteView(note) } else { Text("No command matches") }
                }
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(14)
            }
        }
        .background {
            // Lifted off the timeline it covers. The shadow is the shape's only: on the whole
            // view, it would flatten the rows' secondary text out of sight.
            RoundedRectangle(cornerRadius: 18)
                .fill(Color(.systemBackground))
                .shadow(color: .black.opacity(0.12), radius: 12, y: 4)
        }
        .overlay(RoundedRectangle(cornerRadius: 18).strokeBorder(Color(.separator), lineWidth: 1 / scale))
        .onAppear {
            if count > 0 {
                AccessibilityNotification.Announcement(String(localized: "\(count) commands")).post()
            }
        }
    }

    /// What of the session's own commands isn't listed, and why.
    private enum Note: Equatable {
        case loading, failed(String), offline
    }

    private var note: Note? {
        switch session.commandsState {
        case .loading: return .loading
        case .notLoaded where host.state == .online: return .loading
        case .failed(let why) where session.commands.isEmpty: return .failed(why)
        default: return session.commands.isEmpty && host.state != .online ? .offline : nil
        }
    }

    @ViewBuilder private func noteView(_ note: Note) -> some View {
        switch note {
        case .loading:
            loading
        case .failed(let why):
            Label {
                Text("The commands couldn't be loaded: \(why)")
            } icon: {
                Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(Color.warningText)
            }
        case .offline:
            Text("Connect to the Mac to see commands")
        }
    }

    private var loading: some View {
        HStack(spacing: 8) {
            ProgressView().controlSize(.small)
            Text("Loading commands…")
        }
    }

    private func row(_ command: SlashCommand) -> some View {
        let enabled = command.run != .none
        let written = SlashPalette.written(command, agent: agent)
        let tag = SlashPalette.tag(command)
        let about = SlashPalette.about(command, agent: agent, inPlace: session.takesSettingsAnytime)
        return Button {
            choose(command)
        } label: {
            VStack(alignment: .leading, spacing: 2) {
                HStack(alignment: .firstTextBaseline) {
                    highlighted(written)
                        .font(.body.monospaced().weight(.semibold))
                        .lineLimit(1)
                        .truncationMode(.middle)
                    Spacer(minLength: 8)
                    if let tag, !typeSize.isAccessibilitySize {
                        Text(verbatim: tag).font(.caption).foregroundStyle(.secondary).lineLimit(1)
                    }
                }
                // Greyed when it can't run here; why, below, stays legible.
                .opacity(enabled ? 1 : 0.4)
                if !about.isEmpty {
                    Text(verbatim: about)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .lineLimit(typeSize.isAccessibilitySize ? nil : 2)
                }
                if let tag, typeSize.isAccessibilitySize {
                    Text(verbatim: tag).font(.caption).foregroundStyle(.secondary)
                }
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 7)
            .frame(maxWidth: .infinity, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(!enabled)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(Self.spoken(command, written: written, tag: tag))
        .accessibilityValue(about)
        .accessibilityAddTraits(.isButton)
    }

    /// The name, with the sigil and the part typed in the accent color: `/re` in `/review-pr`.
    private func highlighted(_ written: String) -> Text {
        var shown = AttributedString(written)
        if let sigil = shown.characters.indices.first {
            shown[sigil..<shown.characters.index(after: sigil)].foregroundColor = .accentColor
        }
        let name = written.dropFirst()
        if !query.isEmpty, let range = name.range(of: query, options: .caseInsensitive) {
            let offset = written.distance(from: written.startIndex, to: range.lowerBound)
            let lower = shown.characters.index(shown.startIndex, offsetBy: offset)
            let upper = shown.characters.index(lower, offsetBy: name.distance(from: range.lowerBound, to: range.upperBound))
            shown[lower..<upper].foregroundColor = .accentColor
        }
        return Text(shown)
    }

    /// "slash review-pr, Project": the sigil read as a word.
    private static func spoken(_ command: SlashCommand, written: String, tag: String?) -> String {
        let name = written.hasPrefix("$")
            ? String(localized: "dollar \(command.name)") : String(localized: "slash \(command.name)")
        return [name, tag].compactMap { $0 }.joined(separator: ", ")
    }
}
