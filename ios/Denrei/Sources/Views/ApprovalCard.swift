import DenreiKit
import SwiftUI

/// The open approval, pinned above the composer.
struct ApprovalCard: View {
    let approval: ApprovalRequest
    let agent: Agent
    /// The session's project directory, to point out a request that runs elsewhere.
    var projectDir: String?
    /// False while not connected, or while the app catches up with the Mac (this may no
    /// longer be the open one).
    var actionable = true
    /// How tall the card may be: it scrolls as a whole where it doesn't fit, and with hardly
    /// any room (a large text size, a phone on its side, the keyboard) opens in a sheet.
    var available: CGFloat = .infinity
    /// It is asked by a turn started in a terminal at the Mac (Codex), where it can be answered too.
    var atMac = false
    /// Whether the answer was taken up: not when Face ID was cancelled, say.
    let decide: (Decision, String?) async -> Bool

    @State private var busy = false
    @State private var denying = false
    @State private var reason = ""
    @State private var showInput = false
    @State private var reviewing = false
    @Environment(AppLock.self) private var lock
    @Environment(\.dynamicTypeSize) private var typeSize
    @Environment(\.verticalSizeClass) private var heightClass

    private var tight: Bool { typeSize.isAccessibilitySize || heightClass == .compact }

    var body: some View {
        Group {
            // Not while a reason is being written here: its keyboard takes the room.
            if available < 200, !denying || reviewing {
                Button { reviewing = !lock.locked } label: {
                    Label { Text("Review \(approval.tool)") } icon: {
                        Image(systemName: "hand.raised.fill").foregroundStyle(Color.attentionMark)
                    }
                        .lineLimit(1)
                        .padding(12)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .contentShape(Rectangle())
                }
            } else {
                ScrollView { card(height: tight ? nil : 260) }
                    .scrollBounceBehavior(.basedOnSize)
                    .frame(maxHeight: max(available, 120))
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .sheet(isPresented: $reviewing, onDismiss: { denying = false }) {
            NavigationStack {
                ScrollView { card(height: nil) }
                    .navigationTitle("Approval")
                    .navigationBarTitleDisplayMode(.inline)
                    .toolbar {
                        ToolbarItem(placement: .cancellationAction) {
                            Button(role: .close) { reviewing = false }
                        }
                    }
            }
        }
        .onChange(of: lock.locked) { _, locked in
            // Nothing stays above the lock screen.
            if locked { reviewing = false }
        }
        .background(.background, in: RoundedRectangle(cornerRadius: 14))
        .overlay(RoundedRectangle(cornerRadius: 14).stroke(Color.attentionMark.opacity(0.6)))
        .clipShape(RoundedRectangle(cornerRadius: 14))
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Approval for \(approval.tool): \(approval.command ?? approval.summary)")
    }

    /// `height`: how tall what will run may be before it scrolls by itself.
    private func card(height: CGFloat?) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Image(systemName: "hand.raised.fill").foregroundStyle(Color.attentionMark)
                    .accessibilityHidden(true)
                Text(approval.tool).bold()
                    .accessibilityLabel("Approval for \(approval.tool)")
                    .accessibilityAddTraits(.isHeader)
                Spacer()
                let until = Date(timeIntervalSince1970: TimeInterval(approval.waitUntil) / 1000)
                // Only the last hour counts down: a wait of days would only show a long number.
                TimelineView(.explicit([until.addingTimeInterval(-3600), until])) { _ in
                    // By the clock: the first entry is drawn before its time has come. A second
                    // more, for one that is drawn a moment early.
                    let now = Date.now
                    if until > now, until.timeIntervalSince(now) <= 3601 {
                        let left = Text(timerInterval: now...until, countsDown: true)
                        Text("\(left) left", comment: "The time an approval still waits for an answer")
                            .font(.caption.monospacedDigit())
                            .foregroundStyle(.secondary)
                            .accessibilityLabel(atMac ? "Can be answered only at the Mac from \(until, style: .time)"
                                                : "Denied at \(until, style: .time) without an answer")
                    }
                }
            }
            if approval.unseen {
                WarningLabel("Has characters that don't show. Each is shown by its code, such as ‹U+200B›.").font(.caption)
            }
            if approval.displayable {
                // What will run, in full: the command or the diff, and the whole input
                // (open by default when there is neither, or the diff isn't all of it).
                Capped(height: height) {
                    VStack(alignment: .leading, spacing: 6) {
                        if let cwd = approval.cwd {
                            let elsewhere = approval.runsOutside(projectDir)
                            Group {
                                if elsewhere {
                                    WarningLabel("Runs outside the project, in \(cwd)").font(.footnote.bold())
                                } else {
                                    Label("In \(cwd)", systemImage: "folder").font(.caption).foregroundStyle(.secondary)
                                }
                            }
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
                            DiffView(diff, detail: approval.diffDetail)
                        }
                        if showsInputByDefault || showInput {
                            Text(approval.input.json)
                                .font(.caption.monospaced())
                                .textSelection(.enabled)
                                .frame(maxWidth: .infinity, alignment: .leading)
                        }
                    }
                }
                if agent == .claude, approval.options.contains(.allowSession) {
                    SessionRulesText(lines: approval.sessionRules.map(\.text), known: approval.sessionRulesKnown,
                                     partial: approval.sessionRulesPartial)
                }
                if !approval.exact {
                    WarningLabel(atMac
                                 ? "A number in this request can't be shown exactly as the Mac sent it. Answer it at the Mac, or deny it."
                                 : "A number in this request can't be shown exactly as the Mac sent it, so it can only be denied.")
                        .font(.caption)
                }
                if !showsInputByDefault {
                    Button(showInput ? "Hide the full input" : "Show the full input") { showInput.toggle() }
                        .font(.caption)
                }
                if denying {
                    TextField("Reason (optional)", text: $reason)
                        .textFieldStyle(.roundedBorder)
                }
                if agent == .codex {
                    Text("Allow applies to this request only.")
                        .font(.caption).foregroundStyle(.secondary)
                }
                // In a row, or one under the other where they don't fit.
                ViewThatFits(in: .horizontal) {
                    HStack {
                        leading
                        Spacer()
                        trailing
                    }
                    .fixedSize(horizontal: false, vertical: true)
                    VStack(spacing: 8) {
                        trailing
                        leading
                    }
                    .frame(maxWidth: .infinity)
                }
                .disabled(busy || !actionable)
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
    }

    @ViewBuilder private var leading: some View {
        if denying {
            Button("Cancel") { denying = false }
                .buttonStyle(.bordered)
                .buttonBorderShape(.capsule)
                .tint(.gray)
        } else if approval.options.contains(.deny) {
            Button("Deny", role: .destructive) { denying = true }
                .buttonStyle(.bordered)
                .buttonBorderShape(.capsule)
                .tint(.red)
        }
    }

    @ViewBuilder private var trailing: some View {
        if denying {
            Button("Deny", role: .destructive) { send(.deny, reason.isEmpty ? nil : reason) }
                .buttonStyle(.borderedProminent)
                .buttonBorderShape(.capsule)
                .tint(.red)
        } else {
            if agent == .claude, approval.options.contains(.allowSession) {
                Button("Allow for this session") { send(.allowSession, nil) }
                    .buttonStyle(.bordered)
                    .buttonBorderShape(.capsule)
                    // Untinted, the bordered fill doesn't show on the card.
                    .tint(.accentColor)
                    // Not next to a rule that can't be shown exactly (masked).
                    .disabled(!approval.sessionExact || !approval.exact)
            }
            if approval.options.contains(.allow) {
                Button("Allow") { send(.allow, nil) }
                    .buttonStyle(.borderedProminent)
                    .buttonBorderShape(.capsule)
                    .disabled(!approval.exact)
            }
        }
    }

    private var showsInputByDefault: Bool {
        approval.diffPartial || (approval.command == nil && approval.diff == nil)
    }

    private func send(_ decision: Decision, _ reason: String?) {
        busy = true
        Task {
            let taken = await decide(decision, reason)
            busy = false
            guard taken else { return }
            denying = false
            reviewing = false
        }
    }
}

/// Scrolls beyond `height`; as tall as its content without one.
private struct Capped<Content: View>: View {
    let height: CGFloat?
    @ViewBuilder let content: Content

    var body: some View {
        if let height {
            ScrollView { content }
                .scrollBounceBehavior(.basedOnSize)
                .frame(maxHeight: height)
                .fixedSize(horizontal: false, vertical: true)
        } else {
            content
        }
    }
}

/// What Allow for this session grants besides this request (Claude's suggested rules).
struct SessionRulesText: View {
    let lines: [String]
    /// All of them are known exactly.
    let known: Bool
    /// Masking changed them: not all of what they grant is shown.
    var partial = false

    var body: some View {
        Group {
            if partial {
                Text("Allow for this session would also add rules that masking changed, so they can't be shown in full here: \(lines.joined(separator: "; ")). Only this request can be allowed.")
            } else if !known {
                Text("Allow for this session would also change rules that can't be shown in full here: \(lines.joined(separator: "; ")). Only this request can be allowed.")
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
        WarningLabel("Diff incomplete: it doesn't show the whole change")
            .font(.footnote.bold())
            .frame(maxWidth: .infinity, alignment: .leading)
    }
}
