import SwiftUI

/// The mic: tap to start and tap again to stop, or hold it while speaking and release.
struct MicButton: View {
    let voice: VoiceInput
    /// What was said, once listening stops.
    let said: (String) -> Void
    var watchSilence = false

    @State private var pressedAt: Date?
    @State private var startedByPress = false

    var body: some View {
        let listening = voice.state == .listening
        Group {
            if voice.state == .preparing || voice.state == .finishing {
                ProgressView()
            } else {
                Image(systemName: listening ? "mic.fill" : "mic")
                    .foregroundStyle(listening ? AnyShapeStyle(.red) : AnyShapeStyle(.tint))
                    .symbolEffect(.pulse, isActive: listening)
            }
        }
        .frame(minWidth: 28, minHeight: 28)
        .contentShape(Rectangle())
        .gesture(
            DragGesture(minimumDistance: 0)
                .onChanged { _ in
                    guard pressedAt == nil else { return }
                    pressedAt = .now
                    startedByPress = !voice.active
                    if startedByPress { start() }
                }
                .onEnded { _ in
                    let held = Date.now.timeIntervalSince(pressedAt ?? .now)
                    pressedAt = nil
                    // A tap that started it keeps listening; a hold stops on release, and a
                    // tap while listening stops.
                    if startedByPress, held < 0.5 { return }
                    stop()
                }
        )
        .accessibilityElement()
        .accessibilityAddTraits(.isButton)
        .accessibilityLabel(voice.active ? "Stop dictation" : "Dictate")
        .accessibilityAction { voice.active ? stop() : start() }
    }

    private func start() {
        Task { await voice.start(language: Settings.shared.voiceLanguage, watchSilence: watchSilence) }
    }

    private func stop() {
        Task {
            let text = await voice.stop()
            if !text.isEmpty { said(text) }
        }
    }
}

/// What is being dictated, above the composer.
struct VoiceDraftView: View {
    let voice: VoiceInput

    var body: some View {
        if voice.active || voice.error != nil {
            VStack(alignment: .leading, spacing: 2) {
                if let error = voice.error {
                    Text(error).font(.caption).foregroundStyle(.red)
                }
                if voice.active {
                    Text(voice.draft.isEmpty ? String(localized: "Listening…") : voice.draft)
                        .foregroundStyle(voice.draft.isEmpty ? .secondary : .primary)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(10)
                        .background(.fill.quaternary, in: RoundedRectangle(cornerRadius: 12))
                        .accessibilityLabel("Dictation")
                }
            }
        }
    }
}

extension String {
    /// `self` with `more` after it, on the same line with a space between, or alone.
    func appending(dictation more: String) -> String {
        let base = trimmingCharacters(in: .whitespacesAndNewlines)
        return base.isEmpty ? more : base + " " + more
    }
}
