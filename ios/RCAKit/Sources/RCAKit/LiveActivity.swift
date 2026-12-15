import CryptoKit
import Foundation

// Live Activities (docs/spec/08-notifications.md#live-activities): what one shows, the
// reference of one the daemon started, and the commands about them.

/// What a Live Activity shows: its `ContentState`, as the daemon pushes it and the app first
/// gives it. Times are Unix seconds. Fields it doesn't know are ignored.
public struct LiveActivityContent: Codable, Hashable, Sendable {
    public enum State: String, Codable, Sendable {
        case running
        case needsYou = "needs_you"
        case idle
        case ended
    }

    public var v: Int
    /// `claude` or `codex`.
    public var agent: String
    /// The session's label; the app shows its own neutral name without one.
    public var label: String?
    public var state: State
    /// When the session entered `state`.
    public var since: Int
    /// While a turn runs (`running`, `needs_you`): when it started, and its generation.
    public var started: Int?
    public var gen: Int?
    /// `standard` only: the directory's last component.
    public var dir: String?
    /// `standard` only, while `running`: the tool running.
    public var tool: String?

    public static let maxText = 40

    public init(
        agent: String, label: String? = nil, state: State, since: Int, started: Int? = nil, gen: Int? = nil,
        dir: String? = nil, tool: String? = nil
    ) {
        v = 1
        self.agent = agent
        self.label = label.map(Self.clipped)
        self.state = state
        self.since = since
        let turn = state == .running || state == .needsYou
        self.started = turn ? started : nil
        self.gen = turn ? gen : nil
        self.dir = dir.map(Self.clipped)
        self.tool = state == .running ? tool.map(Self.clipped) : nil
    }

    enum CodingKeys: String, CodingKey {
        case v, agent, label, state, since, started, gen, dir, tool
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        v = try c.decodeIfPresent(Int.self, forKey: .v) ?? 1
        agent = try c.decodeIfPresent(String.self, forKey: .agent) ?? ""
        label = try c.decodeIfPresent(String.self, forKey: .label)
        // A state this app doesn't know reads as idle: nothing to act on.
        state = (try? c.decodeIfPresent(State.self, forKey: .state)) ?? .idle
        since = try c.decodeIfPresent(Int.self, forKey: .since) ?? 0
        started = try c.decodeIfPresent(Int.self, forKey: .started)
        gen = try c.decodeIfPresent(Int.self, forKey: .gen)
        dir = try c.decodeIfPresent(String.self, forKey: .dir)
        tool = try c.decodeIfPresent(String.self, forKey: .tool)
    }

    /// Stop is offered while a turn runs, for the turn it names.
    public var stoppable: Bool { (state == .running || state == .needsYou) && gen != nil }

    static func clipped(_ text: String) -> String { String(text.prefix(maxText)) }
}

/// The `liveactivity.start` reference in the attributes of an activity the daemon started: a
/// message the host sealed to this device, naming the session.
public struct LiveActivityReference: Equatable, Sendable {
    /// 16 bytes, base64url: `liveactivity.token` names it as `ref`.
    public let id: String
    public let session: String
    /// Unix seconds.
    public let at: Int64

    /// It is accepted within an hour of `at`.
    public static let maxAge: Int64 = 3600

    public enum Failure: Error, Equatable, Sendable {
        case unopened
        case malformed
        case expired
    }

    /// Opens `ref` (base64url of the sealed message) from `host`, and checks its time.
    public static func open(
        _ ref: String, host: PairedHost, deviceID: KeyID, box: P256.KeyAgreement.PrivateKey, now: Int64
    ) throws(Failure) -> LiveActivityReference {
        let json: Data
        do {
            json = try SealedPush.fromHost(try Base64URL.decode(ref), host: host, deviceID: deviceID, box: box)
        } catch {
            throw .unopened
        }
        guard let object = try? JSONDecoder().decode([String: JSONValue].self, from: json),
              object["t"] == .string("liveactivity.start"),
              case .string(let id)? = object["id"], let raw = try? Base64URL.decode(id), raw.count == 16,
              case .string(let session)? = object["s"], !session.isEmpty,
              case .integer(let at)? = object["at"]
        else { throw .malformed }
        guard at <= now + 300, now - at <= maxAge else { throw .expired }
        return LiveActivityReference(id: id, session: session, at: at)
    }
}

extension LiveActivityReference {
    /// For tests and the dev client: the plaintext of a reference.
    public static func plaintext(id: String, session: String, at: Int64) -> Data {
        Data(JSONText.object([
            ("t", .string("liveactivity.start")), ("id", .string(id)), ("s", .string(session)), ("at", .int(at)),
        ]).serialized.utf8)
    }
}

/// Live Activity ids as the daemon takes them: 1 to 64 of `A-Z`, `a-z`, `0-9` and `-`.
public enum LiveActivityID {
    public static func valid(_ id: String) -> Bool {
        (1...64).contains(id.count) && id.allSatisfy { $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "-") }
    }

    /// The push address slot of an activity.
    public static func slot(_ id: String) -> String { "liveactivity:\(id)" }
}
