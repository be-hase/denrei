import ActivityKit
import AppIntents
import DenreiKit
import Foundation

// Shared by the app and the widget extension: the Live Activity's type, and the intents its
// buttons run (docs/spec/08-notifications.md#live-activities).

/// One session's Live Activity. `host` is the host's id; `ref` the sealed reference of one
/// the daemon started, empty for one the app started.
struct DenreiActivityAttributes: ActivityAttributes {
    typealias ContentState = LiveActivityContent

    var host: String
    var ref: String
}

/// What the intents ask of the app, which runs them: set by the app as it starts.
@MainActor
enum LiveActivityActions {
    /// Stops the turn `gen` of the activity's session.
    static var stop: ((_ activity: String, _ gen: Int) async -> Bool)?
}

/// Stop, on a Live Activity: a sealed `turn.stop` for the turn it shows, to the host and
/// session the app recorded for the activity. The app doesn't open. On a locked device, iOS
/// asks for Face ID or the passcode before it runs.
struct StopTurnIntent: LiveActivityIntent {
    static let title: LocalizedStringResource = "Stop"
    static let description = IntentDescription("Stops the turn the Live Activity shows.")
    static let isDiscoverable = false
    static let authenticationPolicy: IntentAuthenticationPolicy = .requiresAuthentication

    @Parameter(title: "Activity") var activity: String
    @Parameter(title: "Turn") var gen: Int

    init() {}

    init(activity: String, gen: Int) {
        self.activity = activity
        self.gen = gen
    }

    @MainActor
    func perform() async throws -> some IntentResult {
        _ = await LiveActivityActions.stop?(activity, gen)
        return .result()
    }
}

enum LiveActivityLinks {
    /// Opens the app at the activity's session.
    static func open(_ activity: String) -> URL {
        var c = URLComponents()
        c.scheme = "denrei"
        c.host = "activity"
        c.queryItems = [URLQueryItem(name: "id", value: activity)]
        return c.url!
    }

    /// The activity a link opens.
    static func activity(in url: URL) -> String? {
        guard url.scheme == "denrei", url.host() == "activity",
              let id = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems?.first(where: { $0.name == "id" })?.value,
              LiveActivityID.valid(id)
        else { return nil }
        return id
    }

    /// Opens the app at a session (the attention widget).
    static func session(host: String, session: String) -> URL {
        var c = URLComponents()
        c.scheme = "denrei"
        c.host = "session"
        c.queryItems = [URLQueryItem(name: "host", value: host), URLQueryItem(name: "s", value: session)]
        return c.url!
    }

    static func session(in url: URL) -> (host: String, session: String)? {
        guard url.scheme == "denrei", url.host() == "session",
              let items = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems,
              let host = items.first(where: { $0.name == "host" })?.value,
              let s = items.first(where: { $0.name == "s" })?.value
        else { return nil }
        return (host, s)
    }
}
