import Foundation

/// This device's notification preferences, as `push.prefs` carries them
/// (docs/spec/08-notifications.md#quiet-hours-and-preferences).
public struct NotificationPrefs: Codable, Equatable, Sendable {
    public enum Turn: String, Codable, Sendable, CaseIterable {
        case off
        /// Turns started from a device.
        case device
        case all
    }

    /// Quiet hours: minutes after local midnight, from `start` up to `end`, wrapping past
    /// midnight when `start > end`. `utcOffset` is the device's offset from UTC in seconds.
    public struct Quiet: Codable, Equatable, Sendable {
        public var start: Int
        public var end: Int
        public var utcOffset: Int

        public init(start: Int, end: Int, utcOffset: Int) {
            self.start = start
            self.end = end
            self.utcOffset = utcOffset
        }

        enum CodingKeys: String, CodingKey {
            case start, end
            case utcOffset = "utc_offset"
        }

        /// Within the ranges the daemon takes.
        public var valid: Bool {
            (0...1439).contains(start) && (0...1439).contains(end) && (-50400...50400).contains(utcOffset)
        }
    }

    public var approval = true
    public var question = true
    public var turn = Turn.device
    public var connection = false
    public var problem = true
    public var quiet: Quiet?
    /// `off`, `minimal` or `standard`: the detail of Live Activities; `off` starts none.
    public var liveActivity = "minimal"
    /// Whether the Mac may start a Live Activity for a session that needs you.
    public var liveActivityStart = false

    /// Live Activities are on.
    public var liveActivitiesOn: Bool { liveActivity != "off" }

    public init() {}

    enum CodingKeys: String, CodingKey {
        case approval, question, turn, connection, problem, quiet
        case liveActivity = "live_activity"
        case liveActivityStart = "live_activity_start"
    }

    /// Missing fields take their defaults, as the daemon reads them.
    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let d = NotificationPrefs()
        approval = try c.decodeIfPresent(Bool.self, forKey: .approval) ?? d.approval
        question = try c.decodeIfPresent(Bool.self, forKey: .question) ?? d.question
        turn = try c.decodeIfPresent(Turn.self, forKey: .turn) ?? d.turn
        connection = try c.decodeIfPresent(Bool.self, forKey: .connection) ?? d.connection
        problem = try c.decodeIfPresent(Bool.self, forKey: .problem) ?? d.problem
        quiet = try c.decodeIfPresent(Quiet.self, forKey: .quiet)
        liveActivity = try c.decodeIfPresent(String.self, forKey: .liveActivity) ?? d.liveActivity
        liveActivityStart = try c.decodeIfPresent(Bool.self, forKey: .liveActivityStart) ?? d.liveActivityStart
    }

    /// Every field, with `quiet` left out when there are no quiet hours.
    public func encode(to encoder: any Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(approval, forKey: .approval)
        try c.encode(question, forKey: .question)
        try c.encode(turn, forKey: .turn)
        try c.encode(connection, forKey: .connection)
        try c.encode(problem, forKey: .problem)
        try c.encodeIfPresent(quiet, forKey: .quiet)
        try c.encode(liveActivity, forKey: .liveActivity)
        try c.encode(liveActivityStart, forKey: .liveActivityStart)
    }
}
