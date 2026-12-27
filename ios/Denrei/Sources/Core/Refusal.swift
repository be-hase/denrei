import DenreiKit
import Foundation

// What the user is told when something asked of a Mac didn't work, as the core says it
// (daemon/crates/denrei-app/src/refusal.rs).

/// What was asked: one error reads differently for each.
enum Asked: Equatable {
    case other
    /// New Session's list of directories.
    case candidates
    case start
    /// A launch that resumes a conversation.
    case resume
    case settings
    /// To end a session or a launch.
    case end
    /// An image that goes with an instruction.
    case upload
    /// An image, to see it whole.
    case image
    /// A file a reply names.
    case file
    /// The connection itself, to the Mac called `mac`, through the one called `hub`.
    case connect(mac: String, hub: String?)
    case pair

    init(_ op: DenreiKit.Command.Op) {
        self = switch op {
        case .launchCandidates: .candidates
        case .launchStart: .start
        case .launchSettings: .settings
        case .sessionEnd: .end
        default: .other
        }
    }
}

extension Asked: CoreJSON {
    var inJSON: JSONValue {
        switch self {
        case .other: .string("other")
        case .candidates: .string("candidates")
        case .start: .string("start")
        case .resume: .string("resume")
        case .settings: .string("settings")
        case .end: .string("end")
        case .upload: .string("upload")
        case .image: .string("image")
        case .file: .string("file")
        case .connect(let mac, let hub): CoreCall("connect", ["mac": mac, "hub": hub]).inJSON
        case .pair: .string("pair")
        }
    }
}

extension Error {
    /// What the user is told: the app puts it in words when it shows it. An error the core has no
    /// words for says it itself.
    func words(for asked: Asked = .other) -> Said {
        guard let failed = inCore(for: asked) else { return .plain(userText) }
        return SessionCore.ask(CoreCall("refusal", ["failed": failed, "asked": asked])) ?? .plain(String(describing: self))
    }

    private func inCore(for asked: Asked) -> (any CoreJSON)? {
        switch self as any Error {
        case let refused as HostConnection.CommandFailed:
            CoreCall("command", with: Self.answer(refused.code, refused.message))
        case AttachmentTransfer.Failure.refused(let code, let message):
            CoreCall("transfer", with: Self.answer(code, message))
        case AttachmentTransfer.Failure.badAnswer: "bad_answer"
        case AttachmentTransfer.Failure.checksum: "not_intact"
        case let error as ConnectionError: error.inCore(for: asked).map { CoreCall("connection", with: $0) }
        default: nil
        }
    }

    private static func answer(_ code: String?, _ message: MacText?) -> CoreFields {
        ["code": code, "message": message?.english, "detail": message?.detail]
    }
}

extension ConnectionError {
    /// As the core knows it, where it has other words for `asked` than DenreiKit has for it anywhere.
    fileprivate func inCore(for asked: Asked) -> CoreFields? {
        switch (asked, self) {
        case (.upload, _), (.image, _), (.file, _): ["code": "closed"]
        case (.connect, .notFound), (.pair, .notFound): ["code": "not_found"]
        case (.connect, .noAnswer), (.pair, .noAnswer): ["code": "no_answer"]
        case (.connect, .noDirectPath), (.pair, .noDirectPath): ["code": "no_direct_path"]
        case (.connect, .channel(.aborted(let why))), (.pair, .channel(.aborted(let why))): ["code": "aborted", "why": why]
        case (.connect, .relay(.offline)): ["code": "relay_offline"]
        case (.connect, .relay(.rateLimited)): ["code": "relay_limited"]
        case (.connect, .outdated(.app)): ["code": "outdated", "side": "app"]
        case (.connect, .outdated(.mac)): ["code": "outdated", "side": "mac"]
        default: nil
        }
    }
}

/// What to do about a launch of `agent`'s that failed for `reason`, beside that.
func advice(agent: Agent, reason: MacText?) -> Said? {
    reason.flatMap { SessionCore.ask(CoreCall("advice", ["agent": agent.rawValue, "reason": $0.english])) }
}
