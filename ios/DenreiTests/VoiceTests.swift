import AVFoundation
import Foundation
import Testing
@testable import Denrei

@MainActor
struct VoiceTests {
    @Test func wordsAppearOneAfterTheOther() {
        var r = Reveal()
        r.show("こんにちは", at: 10)
        #expect(r.opacity(0, at: 10) == 0 && r.opacity(0, at: 10.25) == 1 && r.opacity(4, at: 10.1) == 0)
        #expect(r.settled(at: 10.3) == 2 && r.moves(at: 10.3) && !r.moves(at: 11))
        // Corrected, what was seen stays as visible; what is new comes after it.
        r.show("今日は。僕の", at: 11)
        #expect(String(r.characters) == "今日は。僕の")
        #expect(r.opacity(4, at: 11) == 1 && r.opacity(5, at: 11) == 0 && r.opacity(5, at: 11.3) == 1)
        // Much at once doesn't fall behind.
        r.show(String(repeating: "あ", count: 80), at: 12)
        #expect(!r.moves(at: 12 + Reveal.most + Reveal.fade + 0.01))
        r.show("", at: 13)
        #expect(r.characters.isEmpty && !r.moves(at: 13))
    }

    @Test func theWaveformShowsWhatIsAboveTheRoom() {
        #expect(VoiceActivity.height(-50, room: -50) == 0 && VoiceActivity.height(-44, room: -50) == 0)
        #expect(VoiceActivity.height(-29, room: -50) == 0.5)
        #expect(VoiceActivity.height(0, room: -50) == 1)
        // In a silent room, what is below any voice stays a dot.
        #expect(VoiceActivity.height(-65, room: -90) == 0)
        var meter = VoiceActivity.Meter()
        for i in 0..<200 { meter.add(Float(i), at: .now, length: .milliseconds(85)) }
        #expect(meter.levels.count == VoiceActivity.Meter.kept && meter.levels.last == 199)
    }

    @Test func repliesAreReadWithoutMarkdownAndWithCodeSummarized() {
        let markdown = """
            # Done

            I changed **two** files in `src/`:

            - [the parser](https://example.com/p) and _its tests_
            > note this

            ```swift
            let a = 1
            let b = 2
            ```

            | File | Lines |
            | --- | --- |
            | a.rs | 12 |
            ---
            ~~~
            one
            """
        #expect(SpokenText.from(markdown: markdown) == """
            Done
            I changed two files in src/:
            the parser and its tests
            note this
            Code block, 2 lines.
            File, Lines
            a.rs, 12
            Code block, 1 line.
            """)
        #expect(SpokenText.from(markdown: "```\nx\n```") == "Code block, 1 line.")
        #expect(SpokenText.from(markdown: "snake_case_name stays") == "snake_case_name stays")
        #expect(SpokenText.from(markdown: "> Quoted:\n> ```\n> a\n> b\n> ```") == "Quoted:\nCode block, 2 lines.")
        // Only a like fence closes one.
        #expect(SpokenText.from(markdown: "````\n> ~~~\n```\nsecret\n````\nAfter") == "Code block, 3 lines.\nAfter")
        #expect(SpokenText.from(markdown: "```\n> ```\nsecret\n```") == "Code block, 2 lines.")
        #expect(SpokenText.from(markdown: "> ~~~\n> code\n\nRestart the server.") == "Code block, 1 line.\nRestart the server.")
    }

    @Test func theVoiceFollowsTheText() {
        #expect(NLLanguageGuess.language(of: "テストを直しました") == "ja-JP")
        #expect(NLLanguageGuess.language(of: "Fixed the tests") == nil)
    }

    @Test func aPauseIsHeardAgainstTheRoom() {
        let start = ContinuousClock.now
        var floor: Float?
        var last: ContinuousClock.Instant?
        // A steady noisy room is no voice.
        for i in 0..<20 { VoiceActivity.hear(-35, at: start + .milliseconds(i * 85), in: &floor, last: &last) }
        #expect(last == nil)
        // A voice well above it is.
        let spoke = start + .seconds(2)
        VoiceActivity.hear(-20, at: spoke, in: &floor, last: &last)
        #expect(last == spoke)
        // A quiet room follows at once: a soft voice above it counts.
        VoiceActivity.hear(-70, at: spoke + .milliseconds(100), in: &floor, last: &last)
        VoiceActivity.hear(-55, at: spoke + .milliseconds(200), in: &floor, last: &last)
        #expect(last == spoke + .milliseconds(200))
    }

    @Test func quietCountsOnlyAudioHeardWithoutAGap() async throws {
        let format = try #require(AVAudioFormat(standardFormatWithSampleRate: 48000, channels: 1))
        func buffer(_ amplitude: Float) throws -> AVAudioPCMBuffer {
            let b = try #require(AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 4800))
            b.frameLength = 4800
            for i in 0..<4800 { b.floatChannelData![0][i] = i % 2 == 0 ? amplitude : -amplitude }
            return b
        }
        let activity = VoiceActivity()
        for _ in 0..<25 { activity.hear(try buffer(0.001)) }
        #expect(activity.quiet >= .seconds(2))
        // A voice starts it again.
        activity.hear(try buffer(0.5))
        #expect(activity.quiet == .zero)
        for _ in 0..<5 { activity.hear(try buffer(0.001)) }
        #expect(activity.quiet > .zero)
        // Frames skipped (by sample time) aren't quiet heard either.
        activity.hear(try buffer(0.001), sampleTime: 0)
        activity.hear(try buffer(0.001), sampleTime: 4800)
        #expect(activity.quiet > .milliseconds(150))
        activity.hear(try buffer(0.001), sampleTime: 14400)
        #expect(activity.quiet < .milliseconds(150))
        // What was said around a gap may have been cut: not sent by itself. Any frame
        // missing counts, as does audio whose continuity can't be checked.
        let gapped = Latch(), contiguous = VoiceActivity(gapped: gapped)
        contiguous.hear(try buffer(0.001), sampleTime: 0)
        contiguous.hear(try buffer(0.001), sampleTime: 4800)
        #expect(!gapped.isSet)
        contiguous.hear(try buffer(0.001), sampleTime: 9601)
        #expect(gapped.isSet)
        let unknown = Latch()
        VoiceActivity(gapped: unknown).hear(try buffer(0.001))
        #expect(unknown.isSet)
        let lost = Latch()
        VoiceActivity(gapped: lost).lost()
        #expect(lost.isSet)
        // A gap in the audio isn't quiet heard.
        try await Task.sleep(for: .milliseconds(400))
        activity.hear(try buffer(0.001))
        #expect(activity.quiet < .milliseconds(200), "only the buffer after the gap")
    }

    /// ↑ sends once the last words are recognized: ✕ until then calls the send off, for what was
    /// typed before too, in the composer and in the side chat.
    @Test func discardingDictationCallsOffTheSendThatWaitsForIt() async {
        let voice = VoiceInput()
        var draft = "delete the old logs"
        func send() -> Task<Bool, Never> {
            Task { await voice.stopToSend { draft = draft.appending(dictation: $0) } }
        }
        voice.listening(to: "but only on staging", until: Task { try? await Task.sleep(for: .seconds(30)) })
        let dropped = send()
        #expect(await eventually { voice.state == .finishing })
        voice.cancel()
        #expect(await !dropped.value && draft == "delete the old logs")
        // Cut short, it is kept to look at, and isn't sent either.
        voice.listening(to: "but only on staging", until: Task { try? await Task.sleep(for: .seconds(30)) })
        let cut = send()
        #expect(await eventually { voice.state == .finishing })
        voice.interrupt("a call")
        #expect(await !cut.value && voice.takeLeftover() == "but only on staging")
        // Left to finish, it goes with what was written; so does what was written alone.
        voice.listening(to: "but only on staging", until: Task {})
        #expect(await send().value && draft == "delete the old logs but only on staging")
        voice.listening(to: "", until: Task {})
        #expect(await send().value && voice.state == .idle)
    }

    @Test func dictationIsAddedToTheDraft() {
        #expect("".appending(dictation: "run the tests") == "run the tests")
        #expect("Please ".appending(dictation: "run them") == "Please run them")
        #expect(VoiceInput.locale(for: .japanese).identifier == "ja-JP")
        #expect(VoiceInput.locale(for: .english).identifier == "en-US")
    }
}
