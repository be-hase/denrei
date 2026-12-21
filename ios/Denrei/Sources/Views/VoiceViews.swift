import DenreiKit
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
                // The microphone is on: plain to see at any moment, not only by its color.
                Image(systemName: listening ? "mic.fill" : "mic")
                    // Quiet beside Send, the one control in the accent color.
                    .foregroundStyle(listening ? AnyShapeStyle(.white) : AnyShapeStyle(.secondary))
                    .padding(8)
                    .background(listening ? AnyShapeStyle(.red) : AnyShapeStyle(.clear), in: Circle())
            }
        }
        .iconButtonSize()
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
        // Nothing to do while it finishes: only how it goes is said.
        .accessibilityAddTraits(voice.state == .finishing ? [] : .isButton)
        .accessibilityRespondsToUserInteraction(voice.state != .finishing)
        .accessibilityLabel(voice.state == .finishing ? "Dictation" : voice.active ? "Stop dictation" : "Dictate")
        .accessibilityValue(state)
        .accessibilityAction { voice.active ? stop() : start() }
    }

    /// How dictation goes, for VoiceOver.
    private var state: String {
        switch voice.state {
        case .idle: ""
        case .preparing: String(localized: "Getting ready")
        case .listening: String(localized: "Listening")
        case .finishing: String(localized: "Finishing")
        }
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

    /// In place of the words, before there are any.
    private var waiting: String {
        switch voice.state {
        case .idle: ""
        case .preparing: String(localized: "Getting ready")
        case .listening: String(localized: "Listening…")
        case .finishing: String(localized: "Finishing")
        }
    }

    var body: some View {
        if voice.active || voice.error != nil {
            VStack(alignment: .leading, spacing: 2) {
                if let error = voice.error {
                    Text(error).font(.caption).foregroundStyle(Color.badText)
                }
                if voice.active {
                    let said = voice.draft.isEmpty ? waiting : voice.draft
                    Text(said)
                        .foregroundStyle(voice.draft.isEmpty ? .secondary : .primary)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(10)
                        .background(.fill.quaternary, in: RoundedRectangle(cornerRadius: 12))
                        .accessibilityLabel("Dictation")
                        .accessibilityValue(said)
                        .accessibilityAddTraits(.updatesFrequently)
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
