import RCAKit
import SwiftUI

/// The open approval, pinned above the composer.
struct ApprovalCard: View {
    let approval: Event.ApprovalRequest
    let agent: Agent
    /// The session's project directory, to point out a request that runs elsewhere.
    var projectDir: String?
    /// False while not connected, or while the app catches up with the Mac (this may no
    /// longer be the open one).
    var actionable = true
    let decide: (Decision, String?) async -> Void

    @State private var busy = false
    @State private var denying = false
    @State private var reason = ""
    @State private var showInput = false

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Image(systemName: "hand.raised.fill").foregroundStyle(.orange)
                Text(approval.tool).bold()
                Spacer()
                let until = Date(timeIntervalSince1970: TimeInterval(approval.waitUntil) / 1000)
                if until > .now {
                    Text(timerInterval: Date.now...until, countsDown: true)
                        .font(.caption.monospacedDigit())
                        .foregroundStyle(.secondary)
                        .accessibilityLabel("Goes back to the Mac in")
                }
            }
            if approval.displayable {
                // What will run, in full: the command or the diff, and the whole input
                // (open by default when there is neither).
                ScrollView {
                    VStack(alignment: .leading, spacing: 6) {
                        if let cwd = approval.cwd {
                            let elsewhere = approval.runsOutside(projectDir)
                            Label(elsewhere ? "Runs outside the project, in \(cwd)" : "In \(cwd)",
                                  systemImage: elsewhere ? "exclamationmark.triangle.fill" : "folder")
                                .font(elsewhere ? .footnote.bold() : .caption)
                                .foregroundStyle(elsewhere ? AnyShapeStyle(.orange) : AnyShapeStyle(.secondary))
                                .textSelection(.enabled)
                                .frame(maxWidth: .infinity, alignment: .leading)
                        }
                        if let command = approval.command {
                            Text(command)
                                .font(.footnote.monospaced())
                                .textSelection(.enabled)
                                .frame(maxWidth: .infinity, alignment: .leading)
                        }
                        if approval.diffPartial {
                            DiffIncomplete()
                        }
                        if let diff = approval.diff {
                            DiffView(diff)
                        }
                        if showsInputByDefault || showInput {
                            Text(approval.input.json)
                                .font(.caption.monospaced())
                                .textSelection(.enabled)
                                .frame(maxWidth: .infinity, alignment: .leading)
                        }
                    }
                }
                .frame(maxHeight: 260)
                .fixedSize(horizontal: false, vertical: true)
                if agent == .claude, approval.options.contains(.allowSession) {
                    SessionRulesText(rules: approval.sessionRules, partial: approval.sessionRulesPartial)
                }
                if !approval.exactNumbers {
                    Text("A number in this request can't be shown exactly as the Mac sent it. Answer it at the Mac, or deny it.")
                        .font(.caption).foregroundStyle(.orange)
                }
                if !showsInputByDefault {
                    Button(showInput ? "Hide the full input" : "Show the full input") { showInput.toggle() }
                        .font(.caption)
                }
                if denying {
                    TextField("Reason (optional)", text: $reason)
                        .textFieldStyle(.roundedBorder)
                }
                HStack {
                    if denying {
                        Button("Cancel") { denying = false }
                        Spacer()
                        Button("Deny", role: .destructive) { send(.deny, reason.isEmpty ? nil : reason) }
                            .buttonStyle(.borderedProminent)
                    } else {
                        if approval.options.contains(.deny) {
                            Button("Deny", role: .destructive) { denying = true }
                                .buttonStyle(.bordered)
                        }
                        Spacer()
                        if agent == .claude, approval.options.contains(.allowSession) {
                            Button("Allow for this session") { send(.allowSession, nil) }
                                .buttonStyle(.bordered)
                                // Not next to a rule that can't be shown exactly (masked).
                                .disabled(!SessionRules.allKnown(approval.sessionRules) || approval.sessionRulesPartial
                                          || !approval.exactNumbers)
                        }
                        if approval.options.contains(.allow) {
                            Button("Allow") { send(.allow, nil) }
                                .buttonStyle(.borderedProminent)
                                .disabled(!approval.exactNumbers)
                        }
                    }
                }
                .disabled(busy || !actionable)
                if agent == .codex {
                    // Codex takes no session-wide rules from hooks (docs/spec/02-agent-adapters.md).
                    Text("Allow applies to this request only. Codex may still ask at the Mac if its rules require approval there.")
                        .font(.caption).foregroundStyle(.secondary)
                }
                if !actionable {
                    Text("Waiting for the Mac before this can be answered…")
                        .font(.caption).foregroundStyle(.secondary)
                }
            } else {
                Text(approval.summary).font(.footnote)
                Text("This request is too large to show here. Answer it at the Mac.")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
        .padding(12)
        .background(.background, in: RoundedRectangle(cornerRadius: 14))
        .overlay(RoundedRectangle(cornerRadius: 14).stroke(.orange.opacity(0.6)))
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Approval for \(approval.tool): \(approval.command ?? approval.summary)")
    }

    private var showsInputByDefault: Bool {
        approval.command == nil && approval.diff == nil
    }

    private func send(_ decision: Decision, _ reason: String?) {
        busy = true
        Task {
            await decide(decision, reason)
            busy = false
            denying = false
        }
    }
}

/// What Allow for this session grants besides this request (Claude's suggested rules).
struct SessionRulesText: View {
    let rules: JSONValue?
    /// Masking changed them: not all of what they grant is shown.
    var partial = false

    var body: some View {
        let lines = SessionRules.lines(rules)
        Group {
            if partial {
                Text("Allow for this session would also add rules that masking changed, so they can't be shown in full here: \(lines.joined(separator: "; ")). Answer at the Mac to grant them.")
            } else if lines.isEmpty {
                Text("Allow for this session adds no rule here: it allows this request only.")
            } else if !SessionRules.allKnown(rules) {
                Text("Allow for this session would also change rules that can't be shown in full here: \(lines.joined(separator: "; ")). Answer at the Mac to grant them.")
            } else {
                Text("Allow for this session also applies, until the session ends: \(lines.joined(separator: "; "))")
            }
        }
        .font(.caption)
        .foregroundStyle(.secondary)
        .textSelection(.enabled)
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// Above a diff that doesn't show the whole change.
struct DiffIncomplete: View {
    var body: some View {
        Label("Diff incomplete: it doesn't show the whole change", systemImage: "exclamationmark.triangle.fill")
            .font(.footnote.bold())
            .foregroundStyle(.orange)
            .frame(maxWidth: .infinity, alignment: .leading)
    }
}
