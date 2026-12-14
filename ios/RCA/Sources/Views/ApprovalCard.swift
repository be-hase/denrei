import RCAKit
import SwiftUI

/// The open approval, pinned above the composer.
struct ApprovalCard: View {
    let approval: Event.ApprovalRequest
    let agent: Agent
    let decide: (Decision, String?) async -> Void

    @State private var busy = false
    @State private var denying = false
    @State private var reason = ""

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
                        .accessibilityLabel("Goes back to the PC in")
                }
            }
            if approval.displayable {
                ScrollView {
                    VStack(alignment: .leading) {
                        if let diff = approval.diff {
                            DiffView(diff)
                        } else {
                            Text(approval.command ?? approval.summary)
                                .font(.footnote.monospaced())
                                .textSelection(.enabled)
                                .frame(maxWidth: .infinity, alignment: .leading)
                        }
                    }
                }
                .frame(maxHeight: 220)
                .fixedSize(horizontal: false, vertical: true)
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
                        Button("Deny", role: .destructive) { denying = true }
                            .buttonStyle(.bordered)
                        Spacer()
                        if agent == .claude, approval.options.contains(.allowSession) {
                            Button("Allow for this session") { send(.allowSession, nil) }
                                .buttonStyle(.bordered)
                        }
                        Button("Allow") { send(.allow, nil) }
                            .buttonStyle(.borderedProminent)
                    }
                }
                .disabled(busy)
            } else {
                Text(approval.summary).font(.footnote)
                Text("This request is too large to show here. Answer it at the PC.")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
        .padding(12)
        .background(.background, in: RoundedRectangle(cornerRadius: 14))
        .overlay(RoundedRectangle(cornerRadius: 14).stroke(.orange.opacity(0.6)))
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Approval for \(approval.tool): \(approval.command ?? approval.summary)")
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
