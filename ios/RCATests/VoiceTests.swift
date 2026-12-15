import Foundation
import Testing
@testable import RCA

@MainActor
struct VoiceTests {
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

    @Test func dictationIsAddedToTheDraft() {
        #expect("".appending(dictation: "run the tests") == "run the tests")
        #expect("Please ".appending(dictation: "run them") == "Please run them")
        #expect(VoiceInput.locale(for: .japanese).identifier == "ja-JP")
        #expect(VoiceInput.locale(for: .english).identifier == "en-US")
    }
}
