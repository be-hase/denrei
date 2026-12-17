@testable import DenreiKit
import Foundation
import Testing

struct ElapsedTests {
    static let english = Locale(identifier: "en_US")
    static let japanese = Locale(identifier: "ja_JP")

    struct Case: Sendable {
        var seconds: TimeInterval
        var en: String
        var ja: String
        var spokenEn: String
        var spokenJa: String
    }

    static let cases: [Case] = [
        Case(seconds: 60, en: "1 min", ja: "1分", spokenEn: "1 minute ago", spokenJa: "1分前"),
        Case(seconds: 959, en: "15 min", ja: "15分", spokenEn: "15 minutes ago", spokenJa: "15分前"),
        Case(seconds: 3599, en: "59 min", ja: "59分", spokenEn: "59 minutes ago", spokenJa: "59分前"),
        Case(seconds: 3600, en: "1 hr", ja: "1時間", spokenEn: "1 hour ago", spokenJa: "1時間前"),
        Case(seconds: 14_340, en: "3 hr", ja: "3時間", spokenEn: "3 hours ago", spokenJa: "3時間前"),
        Case(seconds: 86_399, en: "23 hr", ja: "23時間", spokenEn: "23 hours ago", spokenJa: "23時間前"),
        Case(seconds: 86_400, en: "1 day", ja: "1日", spokenEn: "1 day ago", spokenJa: "1日前"),
        Case(seconds: 3_461_000, en: "40 days", ja: "40日", spokenEn: "40 days ago", spokenJa: "40日前"),
    ]

    /// One unit, rounded down. The formatter's own spaces may be non-breaking ones.
    @Test(arguments: cases) func showsOneUnit(_ each: Case) {
        let now = Date(timeIntervalSince1970: 1_800_000_000)
        let elapsed = Elapsed(since: now.addingTimeInterval(-each.seconds), now: now)
        #expect(elapsed.text(Self.english).replacing(/\s/, with: " ") == each.en)
        #expect(elapsed.text(Self.japanese).replacing(/\s/, with: "") == each.ja)
        #expect(elapsed.spoken(Self.english) == each.spokenEn)
        #expect(elapsed.spoken(Self.japanese).replacing(/\s/, with: "") == each.spokenJa)
    }

    /// The app's language decides the words, and the region stays.
    @Test func formatsInTheAppsLanguage() {
        #expect(Elapsed.locale(Locale(identifier: "en_AU"), language: "en") == Locale(identifier: "en_AU"))
        let english = Elapsed.locale(Self.japanese, language: "en")
        #expect(english.language.languageCode == "en" && english.region == "JP")
        let now = Date(timeIntervalSince1970: 1_800_000_000)
        #expect(Elapsed(since: now.addingTimeInterval(-900), now: now).spoken(english) == "15 minutes ago")
    }

    /// Also what is ahead of this device's clock.
    @Test(arguments: [0, 1, 59.9, -300] as [TimeInterval]) func isNowUnderAMinute(_ seconds: TimeInterval) {
        let now = Date(timeIntervalSince1970: 1_800_000_000)
        let elapsed = Elapsed(since: now.addingTimeInterval(-seconds), now: now)
        #expect(elapsed.text == "now" && elapsed.spoken == "now")
    }
}
