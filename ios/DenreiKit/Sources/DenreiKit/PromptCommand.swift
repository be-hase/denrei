import Foundation

/// A slash command named in an instruction (`prompt.send` `command`, and the `message.user`
/// event the instruction becomes): the daemon builds the text the agent gets from it
/// (docs/spec/05-protocol.md#slash-commands).
public struct PromptCommand: Sendable, Equatable, Hashable {
    /// The command's name, without `/` or `$`.
    public var name: String
    /// What follows the name; empty when there is nothing.
    public var args: String

    public init(name: String, args: String = "") {
        self.name = name
        self.args = args
    }

    var json: [String: String] { args.isEmpty ? ["name": name] : ["name": name, "args": args] }
}
