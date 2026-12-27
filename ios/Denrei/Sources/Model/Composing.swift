import DenreiKit
import Foundation

/// What the core says of a session's composer.
struct ComposerShown: Decodable {
    var sending = false
    fileprivate var said: Said?
    fileprivate var noted: Said?
    /// What is sent waits: for the turn to end, or for the conversation to be closed at the Mac.
    var queues = false
    fileprivate var holds: Said?
    /// The Mac takes something from it now.
    var online = false
    /// Nothing is written.
    var blank = true
    /// What is written can be sent, once there is any or an image, and the images can.
    var takes = false

    init() {}

    private enum CodingKeys: String, CodingKey { case sending, said = "error", noted = "note", queues, holds = "placeholder", online, blank, takes }
}

/// How a session's composer sends what is written (docs/spec/07-ios-app.md#composer), and what it
/// says of that. The core in Rust has the rules (`daemon/crates/denrei-app/src/compose.rs`); this
/// uploads and sends as it says. There is one for as long as its screen is shown: what was said is
/// gone with it, while an instruction on its way goes on.
@MainActor
@Observable
final class Composing {
    let session: SessionModel
    let host: HostConnection
    /// The send that happens by itself, if one is on its way: given up once the composer leaves
    /// the screen, the app the front, or the lock closes.
    @ObservationIgnored private var pending: UUID?
    /// Something may be sent by itself: the app is in front, unlocked, with this session shown.
    @ObservationIgnored var eligible: () -> Bool = { false }
    /// Runs a slash command that isn't the agent's, with its arguments.
    @ObservationIgnored var perform: (SlashCommand, String) -> Void = { _, _ in }

    init(session: SessionModel, host: HostConnection) {
        self.session = session
        self.host = host
    }

    /// Its screen shows: what was said on an earlier one is over.
    func open() {
        guard !opened else { return }
        opened = true
        let _: Nothing? = did(CoreCall("opened"))
    }
    @ObservationIgnored private var opened = false

    private var shown: ComposerShown { session.composer }
    var sending: Bool { shown.sending }
    var error: String? { shown.said?.text }
    /// Why dictation wasn't sent by itself.
    var note: String? { shown.noted?.text }
    /// While a turn runs, what is sent waits for it to end, and while the conversation is open
    /// at the Mac, for it to be closed there; a command the app or the daemon runs now doesn't
    /// (`/btw`, `/copy`).
    var queues: Bool { shown.queues }
    var placeholder: String { shown.holds?.text ?? "" }
    var online: Bool { shown.online }

    /// Nothing written or added.
    var pristine: Bool { shown.blank && session.images.isEmpty }
    var canSend: Bool { shown.takes && !pristine && session.images.sendable }

    /// The name being typed after `/`, while the palette is open.
    var paletteQuery: String? { sending ? nil : session.typed?.query }

    /// Send Again on a refused instruction's row: its text, sent as a new instruction. Only
    /// into an empty composer, so nothing written is lost or sent with it.
    func resend(_ request: ResendRequest) {
        session.resendRequest = nil
        next(did(CoreCall("send_again", ["id": request.commandID, "text": request.text])))
    }

    func dictationBegan() { let _: Nothing? = did(CoreCall("dictation_began")) }

    /// Dictation done: into the composer, and sent at once when that is wanted and safe: the
    /// composer held nothing else, the words are whole and `sure`, and the app is in front,
    /// unlocked, with this session shown. Otherwise it waits for Send.
    func take(_ text: String, sendIfSure: Bool, sure: Bool) {
        next(did(CoreCall("dictated", ["text": text, "send": sendIfSure, "sure": sure && eligible()])), automatic: true)
    }

    /// A send that happens by itself, if one is on its way, isn't to happen any more.
    func revoke() { pending = nil }

    func submit() { next(did(CoreCall("send"))) }

    // What the core says is next

    private enum Next: Decodable {
        /// A command, by its place among those offered.
        case perform(Int, args: String)
        /// The images go first.
        case upload(Int64)
        case send(Int64, PromptAttempt)

        init(from decoder: any Decoder) throws {
            let o = try CoreObject(decoder)
            if let perform = try o.object("perform") {
                self = .perform(try perform("command"), args: try perform.some("args") ?? "")
            } else if let upload = try o.object("upload") {
                self = .upload(try upload("send"))
            } else {
                guard let send = try o.object("send") else {
                    throw DecodingError.dataCorrupted(.init(codingPath: decoder.codingPath, debugDescription: "nothing to do"))
                }
                self = .send(try send("send"), try send("attempt"))
            }
        }
    }

    private func did<Answer: Decodable>(_ what: CoreCall) -> Answer? {
        let images = session.images
        return session.did(CoreCall("composer", ["images": known(images.chips), "sendable": images.sendable, "do": what]))
    }

    /// `automatic`: dictation sending itself, which goes only if still `eligible()` when handed to
    /// the channel.
    private func next(_ what: Next?, automatic: Bool = false) {
        switch what {
        case nil: break
        case .perform(let command, let args): perform(session.commands[command], args)
        case .upload(let send): Task { await self.send(send, nil, automatic: nil) }
        case .send(let send, let attempt):
            let token = automatic ? UUID() : nil
            if let token { pending = token }
            let written = session.draft
            Task { await self.send(send, attempt, automatic: token.map { ($0, written) }) }
        }
    }

    /// Sends instruction `send` as `attempt`, for which its images are uploaded first if there is none.
    /// `automatic`: only the words, as they are now. Anything added before it goes (a photo pasted
    /// meanwhile, an edit) holds it back for review.
    private func send(_ send: Int64, _ attempt: PromptAttempt?, automatic: (token: UUID, written: String)?) async {
        let how: CoreCall
        do {
            var attempt = attempt
            if attempt == nil {
                let uploaded = try await session.images.upload(to: host)
                let then: Next? = did(CoreCall("uploaded", ["send": send, "images": uploaded.own, "ids": uploaded.ids]))
                if case .send(_, let made)? = then { attempt = made }
            }
            // The Mac was seen to have it meanwhile.
            guard let attempt else { return }
            try await host.send(
                .promptSend(session: session.id, text: attempt.text, attachments: attempt.attachments, command: attempt.command),
                commandID: attempt.commandID, sentAt: attempt.sentAt,
                handedOff: { [self] in let _: Nothing? = did(CoreCall("handed", ["send": send])) },
                allowed: { [self] in
                    guard let automatic else { return true }
                    return pending == automatic.token && eligible() && session.images.isEmpty && session.draft == automatic.written
                        && session.elsewhere == nil && !session.may.archived
                })
            how = CoreCall("taken")
        } catch is HostConnection.NotSent {
            how = CoreCall("held")
        } catch let failed as HostConnection.CommandFailed {
            how = CoreCall("refused", ["attachments": failed.code == "bad_attachment", "why": failed.userText])
        } catch is AttachmentTransfer.Failure {
            how = CoreCall("not_uploaded")
        } catch {
            how = CoreCall("lost", ["why": error.userText])
        }
        let _: Nothing? = did(CoreCall("over", ["send": send, "how": how]))
    }
}
