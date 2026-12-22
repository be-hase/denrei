import DenreiKit
import SwiftUI

/// Above the composer while a launched Claude Code conversation is open at the Mac: the Mac
/// refuses instructions until it is closed there (docs/spec/07-ios-app.md#continuing-at-the-mac).
struct AtMacBanner: View {
    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Image(systemName: "desktopcomputer")
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 2) {
                Text("Open at the Mac").font(.subheadline.weight(.semibold))
                Text("Close it there to continue here.")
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

/// Continue at Mac asked for, with or without stopping the turn under way.
struct ContinueAtMac: Identifiable {
    let id = UUID()
    var interrupt: Bool
}

/// Continue at Mac: asks the Mac to let go of the conversation (`session.release`) as it
/// opens, then shows the command that opens it there while the session says the conversation
/// is free: while its Claude Code still runs, it says so and waits.
struct ContinueAtMacSheet: View {
    let host: HostConnection
    let session: SessionModel
    /// Stop the turn under way, so the Mac lets go at once.
    let interrupt: Bool
    @State private var phase = Phase.asking
    @Environment(\.dismiss) private var dismiss

    enum Phase: Equatable {
        case asking
        case done(Release)
        case failed(String)
    }

    var body: some View {
        NavigationStack {
            VStack(alignment: .leading, spacing: 16) {
                switch phase {
                case .asking:
                    HStack(spacing: 10) {
                        ProgressView()
                        Text("Letting go of the conversation…").foregroundStyle(.secondary)
                    }
                case .done(let release):
                    if host.state != .online {
                        Label("The connection to the Mac was lost, so where the conversation is can't be confirmed.",
                              systemImage: "exclamationmark.circle.fill")
                            .foregroundStyle(.secondary)
                    } else if session.held == .mac {
                        Text("Open at the Mac").font(.headline)
                        Text("Close it there to continue here.")
                            .foregroundStyle(.secondary)
                    } else if session.held == .leftover {
                        Text("A Claude Code process from before denrei restarted may still run this conversation. End it at the Mac first.")
                            .foregroundStyle(.secondary)
                    } else if let command = session.commandToContinueAtMac(online: true) {
                        Text("denrei let go of this conversation. Run this in a terminal on the Mac to continue it there:")
                        CommandToCopy(command: command)
                        Text("To continue here again, close it at the Mac, then send an instruction.")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    } else {
                        HStack(alignment: .firstTextBaseline, spacing: 10) {
                            ProgressView()
                            Text(release.when == .afterTurn && session.held == .daemon
                                 ? "denrei lets go of this conversation when this turn ends. The command to continue it at the Mac shows here then."
                                 : "Letting go of the conversation…")
                                .foregroundStyle(.secondary)
                        }
                        Text("Don't open it at the Mac until then: denrei still runs it.")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                case .failed(let why):
                    Label(why, systemImage: "exclamationmark.circle.fill")
                        .foregroundStyle(Color.badText)
                    Button("Try Again") { Task { await ask() } }
                        .buttonStyle(.bordered)
                        .disabled(host.state != .online)
                }
                Spacer()
            }
            .padding()
            .navigationTitle("Continue at Mac")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
        }
        .presentationDetents([.medium])
        .task { await ask() }
    }

    private func ask() async {
        phase = .asking
        do {
            phase = .done(try await host.release(session, interrupt: interrupt))
        } catch {
            phase = .failed(LaunchRefusal.text(error, for: .release))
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
