import DenreiKit
import Foundation

/// What the core has kept about the launches of a Mac, across restarts of the app: as it gave it, by
/// its name there and the Mac's id.
enum KeptLaunches {
    private static let names = [
        "launch.unanswered", "launch.settled", "launches.unseen", "notices.dismissed", "launches.started", "launches.seen", "launches.commands",
    ]

    private static func key(_ name: String, _ host: String) -> String { name + "." + host }

    static func read(host: String, in defaults: UserDefaults = .standard) -> CoreFields {
        var kept: CoreFields = [:]
        for name in names { kept[name] = defaults.data(forKey: key(name, host)).flatMap { try? JSONDecoder().decode(JSONValue.self, from: $0) } }
        return kept
    }

    /// Nil: nothing of it any more.
    static func keep(_ value: JSONValue?, _ name: String, host: String, in defaults: UserDefaults = .standard) {
        if let value, let data = try? JSONEncoder().encode(value) {
            defaults.set(data, forKey: key(name, host))
        } else {
            defaults.removeObject(forKey: key(name, host))
        }
    }

    /// Takes over what a version of the app that had these rules itself (0.2.10 and before) kept.
    static func bringUp(host: String, in defaults: UserDefaults = .standard) {
        func old<Value: Decodable>(_ name: String) -> Value? {
            defaults.data(forKey: name + host).flatMap { try? JSONDecoder().decode(Value.self, from: $0) }
        }
        func list(_ texts: [String]) -> JSONValue? { texts.isEmpty ? nil : .object(["list": texts.inJSON]) }
        let was: [(key: String, name: String, value: JSONValue?)] = [
            ("unansweredLaunch.", "launch.unanswered", (old("unansweredLaunch.") as OldUnanswered?)?.inJSON),
            ("settledLaunch.", "launch.settled", (old("settledLaunch.") as OldSettled?)?.inJSON),
            ("unseenLaunchFailures.", "launches.unseen",
             (old("unseenLaunchFailures.") as [OldFailure]?).flatMap { $0.isEmpty ? nil : .object(["list": $0.inJSON]) }),
            ("hostNoticesDismissed.", "notices.dismissed",
             (defaults.array(forKey: "hostNoticesDismissed." + host) as? [Int64]).flatMap { list($0.map(String.init)) }),
            ("launchesStartedHere.", "launches.started", defaults.stringArray(forKey: "launchesStartedHere." + host).flatMap(list)),
            ("launchFailuresSeen.", "launches.seen", defaults.stringArray(forKey: "launchFailuresSeen." + host).flatMap(list)),
            ("launchCommandsSent.", "launches.commands", defaults.stringArray(forKey: "launchCommandsSent." + host).flatMap(list)),
        ]
        for (old, name, value) in was where defaults.object(forKey: old + host) != nil {
            if let value { keep(value, name, host: host, in: defaults) }
            defaults.removeObject(forKey: old + host)
        }
    }

    private struct OldRequest: Decodable, CoreJSON {
        var agent, path, name: String
        var git, worktree: Bool
        var prompt: String
        var attachments: [String]?
        var model, effort, mode, resume: String?
        var takeOver: TakeOver?
        var copy, read: Bool?
        var resumeTitle, draft: String?

        var inJSON: JSONValue {
            LaunchRequest(
                agent: Agent(rawValue: agent), candidate: LaunchCandidate(name: name, path: path, lastUsed: 0, git: git), worktree: worktree,
                prompt: prompt, attachments: attachments ?? [], settings: LaunchSettings(model: model, effort: effort, mode: mode),
                resume: resume, takeOver: takeOver, copy: copy ?? false, read: read ?? false, resumeTitle: resumeTitle, draft: draft
            ).inJSON
        }
    }

    private struct OldUnanswered: Decodable {
        var request: OldRequest
        var commandID: String
        var sentAt: Date

        var inJSON: JSONValue { CoreFields(["request": request, "command": commandID, "at": sentAt.unixMilliseconds]).inJSON }
    }

    private struct OldSettled: Decodable {
        var commandID: String
        var launch: String?
        var refusal: String?
        var request: OldRequest?
        var attachmentsRefused: Bool?

        var inJSON: JSONValue {
            CoreFields([
                "command": commandID, "launch": launch, "refusal": refusal, "request": request, "attachments_refused": attachmentsRefused ?? false,
            ]).inJSON
        }
    }

    private struct OldFailure: Decodable, CoreJSON {
        var id, agent, path: String
        var worktree: Bool
        var device: String
        var reason: String?
        var detail: JSONValue?
        var inferred: Bool?

        var inJSON: JSONValue {
            CoreFields([
                "launch": id, "agent": agent, "path": path, "worktree": worktree, "state": "failed", "device": device, "reason": reason,
                "detail": detail, "inferred": inferred ?? false,
            ]).inJSON
        }
    }
}
