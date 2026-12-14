import SwiftUI

/// The text field and Send button. While a turn runs, Send says Queue: the daemon delivers
/// the instruction when the turn ends.
struct Composer: View {
    @Bindable var session: SessionModel
    let online: Bool
    let send: (String) async throws -> Void

    @State private var sending = false
    @State private var error: String?
    @FocusState private var focused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            if let error {
                Text(error).font(.caption).foregroundStyle(.red)
            }
            HStack(alignment: .bottom, spacing: 8) {
                TextField(online ? "Instruction" : "Not connected", text: $session.draft, axis: .vertical)
                    .lineLimit(1...8)
                    .focused($focused)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 8)
                    .background(.fill.tertiary, in: RoundedRectangle(cornerRadius: 18))
                Button {
                    submit()
                } label: {
                    if sending {
                        ProgressView()
                    } else if queues {
                        Text("Queue").bold()
                    } else {
                        Image(systemName: "arrow.up.circle.fill").font(.title)
                    }
                }
                .disabled(!canSend)
                .accessibilityLabel(queues ? "Queue" : "Send")
            }
        }
        .padding(.horizontal)
        .padding(.vertical, 8)
    }

    private var queues: Bool {
        session.summary.turn != .idle
    }

    private var canSend: Bool {
        online && !sending && !session.draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private func submit() {
        let raw = session.draft
        let text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return }
        sending = true
        error = nil
        Task {
            do {
                try await send(text)
                // Only what was sent goes: text typed meanwhile stays.
                if session.draft.hasPrefix(raw) {
                    session.draft = String(session.draft.dropFirst(raw.count))
                        .trimmingCharacters(in: .whitespacesAndNewlines)
                } else if session.draft.trimmingCharacters(in: .whitespacesAndNewlines) == text {
                    session.draft = ""
                }
            } catch {
                self.error = String(describing: error)
            }
            sending = false
        }
    }
}
