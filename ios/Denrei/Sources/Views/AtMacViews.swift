import DenreiKit
import SwiftUI

/// The background of a card above the composer.
private struct MacCard<Content: View>: View {
    var vertical: CGFloat = 10
    @ViewBuilder let content: Content

    var body: some View {
        content
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 14)
            .padding(.vertical, vertical)
            .background(.fill.tertiary, in: RoundedRectangle(cornerRadius: 14))
            .padding(.horizontal, TextStyles.side)
            .padding(.top, 8)
    }
}

/// A card above the composer in one line, to leave the conversation its room: who has it at the
/// Mac, with the rest (`about`) in a popover on a tap, and what can be done. `note`: what the
/// button does besides, in a line of its own.
private struct SlimCard<Action: View>: View {
    let title: String
    let about: Text
    var note: Text?
    @ViewBuilder let action: Action
    @State private var showing = false
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        MacCard(vertical: 6) {
            VStack(alignment: .leading, spacing: 4) {
                let row = typeSize.isAccessibilitySize
                    ? AnyLayout(VStackLayout(alignment: .leading, spacing: 8)) : AnyLayout(HStackLayout(spacing: 10))
                row {
                    Button { showing = true } label: {
                        HStack(spacing: 8) {
                            Image(systemName: "desktopcomputer")
                                .foregroundStyle(.secondary)
                                .accessibilityHidden(true)
                            Text(title)
                                .font(.subheadline.weight(.semibold))
                                .multilineTextAlignment(.leading)
                                .fixedSize(horizontal: false, vertical: true)
                            Image(systemName: "info.circle")
                                .font(.footnote)
                                .foregroundStyle(.secondary)
                                .accessibilityLabel("Details")
                        }
                        .frame(maxWidth: .infinity, minHeight: 32, alignment: .leading)
                        .contentShape(.rect)
                    }
                    .buttonStyle(.plain)
                    .accessibilityHint(about)
                    .popover(isPresented: $showing) {
                        // It scrolls where large text doesn't fit.
                        ScrollView {
                            about
                                .font(.footnote)
                                .frame(width: 248, alignment: .leading)
                                .padding()
                        }
                        .scrollBounceBehavior(.basedOnSize)
                        .presentationCompactAdaptation(.popover)
                    }
                    action
                        .controlSize(.small)
                        .fixedSize()
                }
                if let note { note.font(.footnote).foregroundStyle(.secondary) }
            }
        }
    }
}

/// Above the composer while something at the Mac has a launched Claude Code conversation: what
/// it does there, what the instructions sent here wait for, and Continue Here, which has the Mac
/// close a terminal that has it (docs/spec/07-ios-app.md#opening-it-at-the-mac).
struct AtMacBanner: View {
    let host: HostConnection
    let session: SessionModel
    @State private var sending = false
    @State private var asking: AtMac?
    @State private var error: String?

    /// Nil: an older Mac, which doesn't say.
    private var mac: AtMac? { session.atMac }

    private var title: String {
        if mac?.whenIdle == true, mac?.state != .suspended { return String(localized: "Continues Here Once the Mac Is Done") }
        return mac?.place == .claudeApp && mac?.state == .background
            ? String(localized: "Open in the Claude App") : AtMac.label(mac)
    }

    private var text: LocalizedStringKey {
        guard let mac else { return "What you send here is delivered once it's closed there." }
        switch (mac.place, mac.state) {
        case (.claudeApp, .background):
            return "Something still runs or is scheduled there. What you send here is delivered once that is over."
        case (.claudeApp, .waiting):
            return "The Claude app waits for your answer. What you send here is delivered once it's done."
        case (.claudeApp, _):
            return "The Claude app is answering. What you send here is delivered once it's done."
        case (.other, _):
            return "Another program has it open. What you send here is delivered once it's closed there."
        case (.terminal, .suspended):
            return "It's suspended in the terminal (Ctrl-Z). To continue here, bring it back with fg and close it there."
        case (.terminal, _) where mac.hold == nil:
            return "It can't be closed from here. It may be open in more than one terminal. Close it there to continue here."
        case (.terminal, _) where mac.whenIdle:
            return "The terminal at the Mac is closed then, and what you send here is delivered."
        case (.terminal, .idle) where mac.scheduled && session.summary.queue == 0:
            return "To continue here, it is closed in the terminal at the Mac. Anything typed there but not sent is lost. What is scheduled in it runs again once you send something here."
        case (.terminal, .idle):
            return "To continue here, it is closed in the terminal at the Mac. Anything typed there but not sent is lost."
        case (.terminal, .waiting):
            return "It waits for your answer in the terminal. What you send here is queued, and delivered once the conversation is closed there."
        case (.terminal, .background):
            return "Something it started still runs there. What you send here is queued, and delivered once the conversation is closed in the terminal."
        case (.terminal, .busy):
            return "What you send here is queued, and delivered once the conversation is closed in the terminal."
        default:
            return "What you send here is delivered once it's closed there."
        }
    }

    /// In one line, with its text behind the mark: the composer says that what is sent is queued, and
    /// Continue Here asks before it closes anything. An idle terminal's button closes it at once, so
    /// what is lost stays in view, and so does what only the user can do at the Mac.
    private var slim: Bool {
        guard let mac else { return false }
        switch mac.place {
        case .claudeApp: return true
        case .terminal: return mac.state != .suspended && (mac.whenIdle || (mac.hold != nil && mac.state != .idle))
        default: return false
        }
    }

    var body: some View {
        // Not a Group: the question stays when what the Mac does changes the card.
        VStack(spacing: 0) {
            if slim {
                SlimCard(title: title, about: Text(text)) { action }
            } else {
                MacCard { full }
            }
        }
        .takeOverQuestion($asking) { take($0) }
        .alert("Couldn't do that", isPresented: Binding(get: { error != nil }, set: { if !$0 { error = nil } })) {
            Button("OK") {}
        } message: {
            Text(error ?? "")
        }
    }

    private var full: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .firstTextBaseline, spacing: 10) {
                Image(systemName: "desktopcomputer")
                    .foregroundStyle(.secondary)
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 2) {
                    Text(title).font(.subheadline.weight(.semibold))
                    Text(text)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
            }
            .accessibilityElement(children: .combine)
            action.frame(maxWidth: .infinity, alignment: .trailing)
        }
    }

    @ViewBuilder
    private var action: some View {
        if let mac, mac.hold != nil || mac.whenIdle { button(mac, mac.hold ?? "") }
    }

    @ViewBuilder
    private func button(_ mac: AtMac, _ hold: String) -> some View {
        if sending || mac.closing {
            ProgressView()
                .accessibilityLabel("Closing it at the Mac")
        } else if mac.whenIdle {
            Button("Cancel") { take(TakeOver(hold: hold), cancel: true) }
                .buttonStyle(.bordered)
                .disabled(host.state != .online)
        } else {
            Button(mac.state == .idle ? "Continue Here" : "Continue Here…") {
                if mac.state == .idle { take(TakeOver(hold: hold)) } else { asking = mac }
            }
            .buttonStyle(.borderedProminent)
            .disabled(host.state != .online)
        }
    }

    private func take(_ how: TakeOver, cancel: Bool = false) {
        guard !sending else { return }
        sending = true
        Task {
            defer { sending = false }
            do {
                _ = try await host.send(.sessionTakeOver(session: session.id, how, cancel: cancel))
            } catch {
                self.error = error.userText
            }
        }
    }
}

/// Above the composer while the session's Codex thread is archived, in the ChatGPT app say: it goes on
/// once it is taken out of the archive, here or there.
struct ArchivedBanner: View {
    let host: HostConnection
    let session: SessionModel
    @State private var sending = false
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .firstTextBaseline, spacing: 10) {
                Image(systemName: "archivebox")
                    .foregroundStyle(.secondary)
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 2) {
                    Text("Archived").font(.subheadline.weight(.semibold))
                    Text("To go on, unarchive it. It's back in the list at the Mac too then.")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                    if let error {
                        Text(error).font(.footnote).foregroundStyle(Color.warningText)
                    }
                }
            }
            .accessibilityElement(children: .combine)
            Group {
                if sending {
                    ProgressView().accessibilityLabel("Unarchiving")
                } else {
                    Button("Unarchive") { unarchive() }
                        .buttonStyle(.borderedProminent)
                        .disabled(host.state != .online)
                }
            }
            .frame(maxWidth: .infinity, alignment: .trailing)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .background(.fill.tertiary, in: RoundedRectangle(cornerRadius: 14))
        .padding(.horizontal, TextStyles.side)
    }

    private func unarchive() {
        guard !sending else { return }
        sending = true
        error = nil
        Task {
            defer { sending = false }
            do { _ = try await host.send(.sessionUnarchive(session: session.id)) } catch { self.error = error.userText }
        }
    }
}

/// Where a conversation that the Mac has open is about to be opened: it is read here until it goes on
/// here (`AtMacBanner`), or, for one another Codex has, until it is free or goes on in a copy
/// (`ElsewhereBanner`).
struct ReadNote: View {
    let mac: AtMac
    /// There is something written, which opening it doesn't send.
    var written = false

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Image(systemName: "desktopcomputer")
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 2) {
                Text(AtMac.label(mac)).font(.subheadline.weight(.semibold))
                Group {
                    if mac.copy {
                        Text("Because of a limit in Codex, it can only be read here while it's open there. What goes on at the Mac shows here too.")
                    } else {
                        Text("It stays open there, and what goes on at the Mac shows here too. Open it, and you can choose to continue here.")
                    }
                    if written { Text("What you've written isn't sent. It waits in the composer.") }
                }
                .font(.footnote)
                .foregroundStyle(.secondary)
            }
        }
        .accessibilityElement(children: .combine)
    }
}

/// Above the composer while another Codex at the Mac, an app's say, has the session's conversation:
/// it can't be taken over, but it goes on here in a copy, with what is written in the composer
/// (docs/spec/07-ios-app.md#going-on-in-a-copy).
struct ElsewhereBanner: View {
    let host: HostConnection
    let session: SessionModel
    let mac: AtMac
    /// Dictation goes on in the composer: its words would miss the copy.
    let dictating: Bool

    var body: some View {
        SlimCard(title: AtMac.label(mac), about: about, note: note) {
            if session.startingCopy {
                ProgressView().accessibilityLabel("Making the copy")
            } else {
                Button("Continue in a Copy") { Task { await host.continueInCopy(session) } }
                    .buttonStyle(.borderedProminent)
                    .disabled(host.state != .online || !session.images.sendable || dictating)
            }
        }
    }

    /// What the button does with what is written, and what the copy lacks.
    private var note: Text? {
        guard written else { return nil }
        return mac.working
            ? Text("What you've written is sent to the copy. The turn that is running won't be in it.")
            : Text("What you've written is sent to the copy.")
    }

    /// Why nothing can be sent from here, before what can be done about it.
    private var about: Text {
        let why = if let app = mac.app {
            String(localized: "Because of a limit in Codex, nothing can be sent from here while it's open in the \(app) app.")
        } else {
            String(localized: "Because of a limit in Codex, nothing can be sent from here while it's open in another Codex.")
        }
        let next = if mac.working {
            // Quitting the app would stop what runs there.
            String(localized: "To go on now, continue in a copy. The turn that is running won't be in it.")
        } else if let app = mac.app {
            String(localized: "To go on, quit the \(app) app on the Mac, or continue in a copy.")
        } else {
            String(localized: "To go on, close it on the Mac, or continue in a copy.")
        }
        return Text(verbatim: why + "\n" + next)
    }

    private var written: Bool {
        !session.draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || !session.images.isEmpty
    }
}

extension View {
    /// Asks what becomes of what a terminal at the Mac does with a conversation (`mac`, while it
    /// isn't idle), and gives the answer.
    func takeOverQuestion(_ mac: Binding<AtMac?>, choose: @escaping (TakeOver) -> Void) -> some View {
        confirmationDialog("Stop what runs at the Mac?",
                           isPresented: Binding(get: { mac.wrappedValue != nil }, set: { if !$0 { mac.wrappedValue = nil } }),
                           titleVisibility: .visible, presenting: mac.wrappedValue) { mac in
            let hold = mac.hold ?? ""
            Button("Stop and Continue Here", role: .destructive) { choose(TakeOver(hold: hold, interrupt: true)) }
            Button("When It's Done") { choose(TakeOver(hold: hold, whenIdle: true)) }
        } message: { mac in
            if mac.remote {
                Text("Either way it is closed in the terminal at the Mac, and anything typed there but not sent is lost. It is also connected to the Claude app.")
            } else {
                Text("Either way it is closed in the terminal at the Mac, and anything typed there but not sent is lost.")
            }
        }
    }
}

/// Open on Mac: the command that opens a session's conversation in a terminal at the Mac, as
/// the session is now. Once there is none (a command only good while the Mac is connected,
/// the connection lost), the sheet goes away.
struct OpenOnMacSheet: View {
    let host: HostConnection
    let session: SessionModel
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        let command = session.commandAtMac(in: host)
        NavigationStack {
            // Scrolls at the largest text sizes.
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    if let command {
                        switch session.openingAtMac(in: host) {
                        case .there:
                            Text("Run this in a terminal on the Mac to continue this session there:")
                        case .besides:
                            Text("Run this in a terminal on the Mac to open this session there too. You can go on using it here:")
                        case .onceEnded:
                            Text("Codex can't run this session in two places. End it here first, then run this in a terminal on the Mac:")
                        }
                        CommandToCopy(command: command)
                        // `denrei resume`, which the denrei menu on the Mac runs too.
                        if session.handsOverAtMac(in: host) {
                            Text("Or choose it in the denrei menu on the Mac.")
                                .font(.footnote)
                                .foregroundStyle(.secondary)
                        }
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding()
            }
            .scrollBounceBehavior(.basedOnSize)
            .navigationTitle("Open on Mac")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button(role: .close) { dismiss() }
                }
            }
        }
        .presentationDetents([.medium, .large])
        .onChange(of: command == nil, initial: true) { _, gone in
            if gone { dismiss() }
        }
    }
}

/// A command to run at the Mac, selectable, with Copy.
struct CommandToCopy: View {
    let command: String
    @State private var copied = false

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text(command)
                .font(.system(.body, design: .monospaced))
                .textSelection(.enabled)
                .padding(12)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(.secondary.opacity(0.12), in: RoundedRectangle(cornerRadius: 10))
            Button(copied ? "Copied" : "Copy", systemImage: copied ? "checkmark" : "doc.on.doc") {
                UIPasteboard.general.string = command
                copied = true
            }
            .buttonStyle(.borderedProminent)
        }
    }
}
