import DenreiKit
import Foundation

/// The permission modes the app offers, by agent: their names, what each does in a line, and
/// its symbol (docs/spec/07-ios-app.md#composer). `bypassPermissions` never is.
enum PermissionModes {
    /// The modes offered for `agent`: those the Mac listed (`LaunchSettings.permissionModes`;
    /// nil: not asked yet, `LaunchSettings.modes`, which is none for Codex), in the order the
    /// Mac gave (docs/spec/05-protocol.md#launching).
    static func offered(_ agent: Agent, listed: [String]?) -> [String] {
        let modes = (listed ?? LaunchSettings.modes(agent)).filter { $0 != "bypassPermissions" }
        var seen = Set<String>()
        return modes.filter { seen.insert($0).inserted }
    }

    /// A mode's name; one the app has no name for, as the Mac gave it.
    static func name(_ mode: String, agent: Agent) -> String {
        switch (agent, mode) {
        case (.codex, "manual"): String(localized: "Ask for Approval", comment: "Codex's manual approval mode")
        case (.codex, "auto"): String(localized: "Auto-review", comment: "Codex's auto approval mode")
        case (_, "manual"): String(localized: "Ask", comment: "Claude Code's manual permission mode")
        case (_, "acceptEdits"): String(localized: "Accept Edits", comment: "Claude Code's acceptEdits permission mode")
        case (_, "auto"): String(localized: "Auto", comment: "Claude Code's auto permission mode")
        case (_, "plan"): String(localized: "Plan", comment: "Claude Code's plan permission mode")
        case (_, "dontAsk"): String(localized: "Don't Ask", comment: "Claude Code's dontAsk permission mode")
        default: mode
        }
    }

    /// What a mode does, in a line; nil is the agent's default, as set up on the Mac.
    static func about(_ mode: String?, agent: Agent) -> String? {
        switch (agent, mode) {
        case (.claude, nil): String(localized: "As Claude Code is set up on the Mac.")
        case (.codex, nil): String(localized: "As Codex is set up on the Mac.")
        case (.codex, "manual"):
            String(localized: "Always asks before editing files outside the project or using the internet.")
        case (.codex, "auto"): String(localized: "Codex's reviewer on the Mac decides on approvals, not this device.")
        case (_, "manual"): String(localized: "Asks before edits and most commands.")
        case (_, "acceptEdits"): String(localized: "Edits and deletes files in the project without asking.")
        case (_, "plan"): String(localized: "Looks into it before editing, and proposes a plan.")
        case (_, "auto"): String(localized: "Runs what it judges low-risk and blocks the rest; it rarely asks.")
        case (_, "dontAsk"): String(localized: "Never asks: whatever isn't allowed beforehand is refused.")
        default: nil
        }
    }

    /// Its SF Symbol; nil is the default, as set up on the Mac.
    static func symbol(_ mode: String?, agent: Agent) -> String {
        switch (agent, mode) {
        case (_, nil): "gearshape"
        case (.codex, "auto"): "checkmark.shield"
        case (_, "manual"): "hand.raised"
        case (_, "acceptEdits"): "chevron.left.forwardslash.chevron.right"
        case (_, "plan"): "doc.text"
        case (_, "auto"): "bolt"
        case (_, "dontAsk"): "nosign"
        default: "questionmark.circle"
        }
    }

    /// Whether Default is offered: always for Claude Code; for Codex, which can't take a
    /// running session back to its default, only while it is the default.
    static func defaultOffered(_ agent: Agent, current: String?, running: Bool) -> Bool {
        agent == .claude || !running || current == nil
    }
}
