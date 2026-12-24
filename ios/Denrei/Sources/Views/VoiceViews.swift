import DenreiKit
import SwiftUI

/// The mic: tap to start and tap again to stop, or hold it while speaking and release.
struct MicButton: View {
    let voice: VoiceInput
    /// What was said, once listening stops.
    let said: (String) -> Void
    /// The same, when it stops as a held button is released; nil: `said`.
    var released: ((String) -> Void)?
    var watchSilence = false
    /// Shown as a stop button while listening, beside a waveform that says the microphone is
    /// on (`DictationWave`).
    var stops = false

    @State private var pressedAt: Date?
    @State private var startedByPress = false

    var body: some View {
        let listening = voice.state == .listening
        Group {
            if stops, voice.state == .preparing || voice.state == .finishing {
                // Its place in the row, a moment before and after listening.
                RoundAction(symbol: "stop.fill", active: false)
            } else if voice.state == .preparing || voice.state == .finishing {
                ProgressView()
            } else {
                // The microphone is on: plain to see at any moment, not only by its color.
                if listening, stops {
                    RoundAction(symbol: "stop.fill", active: false, second: true)
                } else {
                    Image(systemName: listening ? "mic.fill" : "mic")
                        // Quiet beside Send, the one control in the accent color.
                        .foregroundStyle(listening ? AnyShapeStyle(.white) : AnyShapeStyle(.secondary))
                        .padding(8)
                        .background(listening ? AnyShapeStyle(.red) : AnyShapeStyle(.clear), in: Circle())
                }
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
                    stop(released: startedByPress)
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

    private func stop(released byRelease: Bool = false) {
        Task {
            guard let text = await voice.stop(), !text.isEmpty else { return }
            (byRelease ? released ?? said : said)(text)
        }
    }
}

/// What is being dictated, above the composer.
struct VoiceDraftView: View {
    let voice: VoiceInput
    /// The words show elsewhere (`LiveDictation`): only what went wrong shows here.
    var errorOnly = false

    var body: some View {
        if voice.active && !errorOnly || voice.error != nil {
            VStack(alignment: .leading, spacing: 2) {
                if let error = voice.error {
                    Text(error).font(.caption).foregroundStyle(Color.badText)
                }
                if voice.active, !errorOnly {
                    let said = voice.draft.isEmpty ? voice.waiting : voice.draft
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

/// The voice as it is heard: a bar for each moment, coming in at the right and moving left, a
/// dot where nothing is said.
struct DictationWave: View {
    let voice: VoiceInput
    @Environment(\.accessibilityReduceMotion) private var still

    private static let step: CGFloat = 6
    private static let width: CGFloat = 3

    var body: some View {
        TimelineView(.animation(minimumInterval: still ? 0.25 : nil, paused: voice.state != .listening)) { _ in
            let meter = voice.meter, now = ContinuousClock.now
            Canvas { context, size in
                // Between two buffers it moves on by the time since the last.
                let since = meter.at.map { (now - $0) / meter.length } ?? 0
                let moved = still ? 0 : min(max(since, 0), 1)
                for (n, level) in meter.levels.reversed().enumerated() {
                    let x = size.width - Self.width - (CGFloat(n) + moved) * Self.step
                    guard x > -Self.width else { break }
                    let height = max(Self.width, CGFloat(level) * size.height)
                    let bar = CGRect(x: x, y: (size.height - height) / 2, width: Self.width, height: height)
                    context.fill(Path(roundedRect: bar, cornerRadius: Self.width / 2),
                                 with: level > 0 ? .style(.tint) : .style(.tertiary))
                }
            }
        }
        .frame(height: 24)
        .frame(maxWidth: .infinity)
        // Old ones fade out rather than being cut off.
        .mask(LinearGradient(stops: [.init(color: .clear, location: 0), .init(color: .black, location: 0.12)],
                             startPoint: .leading, endPoint: .trailing))
        .accessibilityHidden(true)
    }
}

/// What is being said, in the composer's field as it is heard, after what is written there: its
/// characters fade in one after the other (`Reveal`). The end stays in view.
struct LiveDictation: View {
    let voice: VoiceInput
    /// What the field has already.
    let written: String

    @Environment(\.accessibilityReduceMotion) private var still
    @State private var reveal = Reveal()
    @State private var moving = false

    private func words(at now: Double) -> AttributedString {
        let before = written.trimmingCharacters(in: .whitespacesAndNewlines)
        let lead = before.isEmpty ? "" : before + " "
        if voice.draft.isEmpty {
            var waiting = AttributedString(voice.waiting)
            waiting.foregroundColor = .secondary
            return AttributedString(lead) + waiting
        }
        // All of it from the start, the rest unseen: lines break where they will.
        let characters = reveal.characters
        let settled = still ? characters.count : reveal.settled(at: now)
        var text = AttributedString(lead + String(characters.prefix(settled)))
        for i in settled..<characters.count {
            var one = AttributedString(String(characters[i]))
            one.foregroundColor = .primary.opacity(reveal.opacity(i, at: now))
            text += one
        }
        return text
    }

    var body: some View {
        TimelineView(.animation(paused: still || !moving)) { context in
            let now = context.date.timeIntervalSinceReferenceDate
            let text = Text(words(at: now)).frame(maxWidth: .infinity, alignment: .leading)
            ViewThatFits(in: .vertical) {
                text
                ScrollView { text }.defaultScrollAnchor(.bottom)
            }
        }
        .frame(maxHeight: 180)
        .fixedSize(horizontal: false, vertical: true)
        .onChange(of: voice.draft, initial: true) { _, draft in
            reveal.show(draft, at: Date.now.timeIntervalSinceReferenceDate)
            moving = true
        }
        .task(id: voice.draft) {
            // Nothing is drawn again once all of it is there.
            try? await Task.sleep(for: .seconds(Reveal.most + Reveal.fade + 0.1))
            if !Task.isCancelled { moving = reveal.moves(at: Date.now.timeIntervalSinceReferenceDate) }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("Dictation")
        .accessibilityValue(voice.draft.isEmpty ? voice.waiting : voice.draft)
        .accessibilityAddTraits(.updatesFrequently)
    }
}

extension VoiceInput {
    /// In place of the words, before there are any.
    var waiting: String {
        switch state {
        case .idle: ""
        case .preparing: String(localized: "Getting ready")
        case .listening: String(localized: "Listening…")
        case .finishing: String(localized: "Finishing")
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
