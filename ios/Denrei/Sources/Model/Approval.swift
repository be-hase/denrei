import DenreiKit
import Foundation

/// An approval the agent waits for, as its card shows it.
struct ApprovalRequest: Decodable {
    let n: Int64
    let tool: String
    let summary: String
    /// JSON as it was sent.
    private let given: String?
    /// What Allow for this session adds, a line each (Claude).
    let sessionRules: [Said]
    /// Masking changed the session rules: what Allow for this session adds isn't all shown.
    let sessionRulesPartial: Bool
    /// All of that is known exactly.
    let sessionRulesKnown: Bool
    /// Allow for this session can be offered: not next to a rule that isn't shown exactly.
    let sessionExact: Bool
    let diff: String?
    /// The diff doesn't show the whole change (too large, or not available).
    let diffPartial: Bool
    /// When `diff` only stands for one not shown: what it says, by code.
    let diffDetail: JSONValue?
    /// The full command text, for shell tools.
    let command: String?
    /// The directory the tool would run in, when the agent says.
    let cwd: String?
    /// The same as it was sent, to compare with the session's.
    private let cwdSent: String?
    /// The texts here have characters that don't show, each marked by its code.
    let unseen: Bool
    let options: [Decision]
    /// Daemon time after which the request is handed back to the Mac.
    let waitUntil: Int64
    /// False if the input couldn't be shown in full: then it must be answered at the Mac.
    let displayable: Bool
    /// Binds a decision to what was shown, opaque: sent back as it is.
    let digest: String?
    /// What is shown of it is all that was sent: every number reads back as written. A request
    /// that isn't is answered at the Mac or denied.
    let exact: Bool

    var input: JSONValue { given.flatMap(JSONValue.init(text:)) ?? .null }

    private enum CodingKeys: String, CodingKey {
        case n, tool, summary, given = "input", sessionRules = "session_rules", sessionRulesPartial = "session_rules_partial"
        case sessionRulesKnown = "session_rules_known", sessionExact = "session_exact", diff, diffPartial = "diff_partial"
        case diffDetail = "diff_detail", command, cwd, cwdSent = "cwd_sent", unseen, options, waitUntil = "wait_until", displayable, digest, exact
    }

    /// Whether the request runs in a directory outside `projectDir` (the session's), by the
    /// paths' components: a subdirectory of the project is inside it. Paths are compared as
    /// written, so a symlink into the project still counts as outside.
    func runsOutside(_ projectDir: String?) -> Bool {
        guard let cwd = cwdSent, let projectDir, !projectDir.isEmpty else { return false }
        let parts = { (p: String) in URL(fileURLWithPath: p).standardizedFileURL.pathComponents }
        let dir = parts(projectDir), here = parts(cwd)
        return !(here.count >= dir.count && Array(here.prefix(dir.count)) == dir)
    }
}
