import Foundation

/// How a question of a side chat stands (`side.updated`, docs/spec/05-protocol.md#side-chats).
public struct SideUpdate: Decodable, Sendable, Equatable {
    /// An open set: one this version doesn't know changes nothing.
    public enum State: String, Sendable {
        /// Asked: the answer is on its way.
        case asking
        case answered
        case failed
        /// A device gave it up.
        case cancelled
        /// The side chat is over: its questions are gone.
        case cleared
    }

    /// The side chat, by the id the device that began it made.
    public var side: String
    /// The question, by the command that asked it (`side.ask`).
    public var commandID: String
    public var state: State
    /// `asking`: what was asked.
    public var question: String?
    /// `answered`: Markdown.
    public var answer: String?
    /// `failed`: why.
    public var reason: MacText?

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: JSONKey.self)
        side = try c.req("side")
        commandID = try c.req("command_id")
        guard let state = State(rawValue: try c.req("state")) else {
            throw DecodingError.dataCorrupted(.init(codingPath: c.codingPath, debugDescription: "unknown state"))
        }
        self.state = state
        question = c.opt("question")
        answer = c.opt("answer")
        reason = (c.opt("reason") as String?).map { MacText($0, detail: c.opt("detail")) }
    }
}

/// The answer to a side question so far: all of it, so each replaces the one before. It comes
/// while the answer is written, and isn't part of the event log.
public struct SidePartial: Decodable, Sendable, Equatable {
    public var s: String
    public var side: String
    public var commandID: String
    public var text: String

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: JSONKey.self)
        s = try c.req("s")
        side = try c.req("side")
        commandID = try c.req("command_id")
        text = try c.req("text")
    }
}
