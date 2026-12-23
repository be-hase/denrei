import DenreiKit
import SwiftUI

/// Above the composer while something at the Mac has a launched Claude Code conversation: what
/// it does there, and what the instructions sent here wait for
/// (docs/spec/07-ios-app.md#opening-it-at-the-mac).
struct AtMacBanner: View {
    /// Nil: an older Mac, which doesn't say.
    let mac: AtMac?

    private var text: LocalizedStringKey {
        switch (mac?.place, mac?.state) {
        case (.claudeApp, .background):
            "Something still runs or is scheduled there. What you send here is delivered once that is over."
        case (.claudeApp, _):
            "The Claude app is answering. What you send here is delivered once it's done."
        case (.other, _):
            "Another program has it open. What you send here is delivered once it's closed there."
        default:
            "What you send here is delivered once it's closed there."
        }
    }

    private var title: String {
        mac?.place == .claudeApp && mac?.state == .background
            ? String(localized: "Open in the Claude App") : AtMac.label(mac)
    }

    var body: some View {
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
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .background(.fill.tertiary, in: RoundedRectangle(cornerRadius: 14))
        .padding(.horizontal)
        .padding(.top, 8)
        .accessibilityElement(children: .combine)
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
                            Text("Or choose it under Conversations from your iPhone in the denrei menu on the Mac.")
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
