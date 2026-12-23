import Foundation

/// How long ago something was, for a list: one unit, rounded down ("15 min", "3 hr",
/// "1 day"), and "now" under a minute, or for a time ahead of this device's clock.
public struct Elapsed: Equatable, Sendable {
    /// `nil` under a minute.
    var unit: Unit?
    var count = 0

    enum Unit: Int { case minute = 60, hour = 3600, day = 86_400 }

    public init(since date: Date, now: Date) {
        let seconds = max(0, now.timeIntervalSince(date))
        unit = [Unit.day, .hour, .minute].first { seconds >= Double($0.rawValue) }
        if let unit { count = Int(seconds / Double(unit.rawValue)) }
    }

    /// The language the app shows, as the catalog's "now" has it, with the region's formats.
    private static var locale: Locale {
        locale(.current, language: Bundle.module.preferredLocalizations.first ?? "en")
    }

    static func locale(_ system: Locale, language: String) -> Locale {
        let shown = Locale.Language.Components(identifier: language)
        // The system's own language, when the app has it: "en-AU" for "en".
        guard system.language.languageCode != shown.languageCode else { return system }
        var parts = Locale.Components(locale: system)
        parts.languageComponents = shown
        parts.languageComponents.region = system.region
        return Locale(components: parts)
    }

    /// To show, in the app's language.
    public var text: String { text(Self.locale) }

    func text(_ locale: Locale) -> String {
        guard let unit else { return String(localized: "now", bundle: .module) }
        let field: Duration.UnitsFormatStyle.Unit = switch unit {
        case .minute: .minutes
        case .hour: .hours
        case .day: .days
        }
        return Duration.seconds(Int64(count) * Int64(unit.rawValue))
            .formatted(.units(allowed: [field], width: .abbreviated).locale(locale))
    }

    /// As the time that has passed, to show where the short form could read as a length, and
    /// for VoiceOver: "15 minutes ago".
    public var spoken: String { spoken(Self.locale) }

    func spoken(_ locale: Locale) -> String {
        guard let unit else { return String(localized: "now", bundle: .module) }
        let formatter = RelativeDateTimeFormatter()
        formatter.locale = locale
        formatter.unitsStyle = .full
        let past = switch unit {
        case .minute: DateComponents(minute: -count)
        case .hour: DateComponents(hour: -count)
        case .day: DateComponents(day: -count)
        }
        let spoken = formatter.localizedString(from: past)
        // The formatter puts a space after the number in Japanese too ("6 時間前"), which the
        // apps' Japanese doesn't have.
        return locale.language.languageCode == .japanese ? spoken.filter { !$0.isWhitespace } : spoken
    }
}
