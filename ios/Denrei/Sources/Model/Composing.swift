import DenreiKit
import Foundation

/// How a session's composer sends what is written (docs/spec/07-ios-app.md#composer), and what it
/// says of that. There is one for as long as its screen is shown: what was said is gone with it,
/// while an instruction on its way goes on.
@MainActor
@Observable
final class Composing {
    let session: SessionModel
    let host: HostConnection
    private(set) var sending = false
    private(set) var error: String?
    /// The instruction whose answer `error` says didn't come: once the Mac is seen to have it, that is over.
    private var errorOf: String?
    /// Why dictation wasn't sent by itself.
    private(set) var note: String?
    /// The composer was empty when dictation started: only then may it be sent by itself.
    @ObservationIgnored private var emptyAtDictation = false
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

    private var images: ImageDraft { session.images }
    private var agent: Agent { session.summary.agent }
    var online: Bool { host.state == .online && session.summary.rc }

    /// The name being typed after `/`, while the palette is open.
    var paletteQuery: String? {
        guard session.summary.status != .closed, !sending else { return nil }
        return SlashPalette.query(session.draft, agent: agent)
    }

    /// Nothing written or added.
    var pristine: Bool { text.isEmpty && images.isEmpty }

    /// While a turn runs, what is sent waits for it to end, and while the conversation is open
    /// at the Mac, for it to be closed there; a command the app or the daemon runs now doesn't
    /// (`/btw`, `/copy`).
    var queues: Bool {
        (session.summary.turn != .idle || session.openAtMac) && !runsNow
    }

    /// The field names a command that runs now rather than being sent to the agent.
    private var runsNow: Bool {
        guard let (command, _) = SlashPalette.named(session.draft, in: session.paletteCommands, agent: agent)
        else { return false }
        return [.daemon, .settings, .newSession].contains(command.run)
    }

    var placeholder: String {
        if host.state != .online { return String(localized: "Not Connected") }
        if session.summary.section == .ended { return String(localized: "Ended") }
        if !online { return String(localized: "Not Connected") }
        if session.elsewhere != nil { return String(localized: "Instruction for the copy") }
        return queues ? String(localized: "Instruction to queue") : String(localized: "Type an instruction")
    }

    private var text: String { session.draft.trimmingCharacters(in: .whitespacesAndNewlines) }

    var canSend: Bool {
        // While another Codex has the conversation, what is written goes with a copy of it
        // (`ElsewhereBanner`). An archived one takes nothing.
        online && (session.elsewhere == nil && !session.archived || runsNow) && !sending && images.sendable && !pristine
    }

    /// The Mac was seen to have an instruction since: its error is over.
    func answered(waiting: [SessionModel.UnansweredPrompt]) {
        guard let errorOf, !waiting.contains(where: { $0.commandID == errorOf }) else { return }
        self.errorOf = nil
        error = nil
    }

    /// Send Again on a refused instruction's row: its text, sent as a new instruction. Only
    /// into an empty composer, so nothing written is lost or sent with it.
    func resend(_ request: ResendRequest) {
        guard pristine, !sending, online else {
            session.resendRequest = nil
            return
        }
        session.resending(request)
        session.draft = request.text
        submit()
    }

    func dictationBegan() {
        emptyAtDictation = pristine
        note = nil
    }

    /// Dictation done: into the composer, and sent at once when that is wanted and safe: the
    /// composer held nothing else, the words are whole and `sure`, and the app is in front,
    /// unlocked, with this session shown. Otherwise it waits for Send.
    func take(_ text: String, sendIfSure: Bool, sure: Bool) {
        let alone = emptyAtDictation && pristine
        session.draft = session.draft.appending(dictation: text)
        guard sendIfSure else { return }
        if alone, sure, eligible() {
            submit(automatic: true)
        } else {
            note = String(localized: "Not sent by itself: look it over, then Send.")
        }
    }

    /// A send that happens by itself, if one is on its way, isn't to happen any more.
    func revoke() { pending = nil }

    /// Sends the composer's instruction. Sent again unchanged after an unknown outcome, it
    /// keeps its command id, so the Mac runs it once. `automatic`: dictation sending itself,
    /// which goes only if still `eligible()` when handed to the channel.
    func submit(automatic: Bool = false) {
        let raw = session.draft
        let typed = self.text
        guard canSend else { return }
        // What sends itself is words, which can't go to these, whatever they name.
        if automatic, session.elsewhere != nil || session.archived { return }
        // A slash command the app runs itself runs here; one the agent runs is named in the
        // instruction, so the Mac checks it and builds what the agent gets.
        let named = automatic ? nil : SlashPalette.named(typed, in: session.paletteCommands, agent: agent)
        if let (command, args) = named, [.daemon, .settings, .newSession].contains(command.run) {
            perform(command, args)
            return
        }
        let slash = named.flatMap { $0.0.run == .agent ? PromptCommand(name: $0.0.name, args: $0.1) : nil }
        let text = slash?.text(for: agent) ?? typed
        // By itself: only the words, as they are now. Anything added before it goes (a photo
        // pasted meanwhile, an edit) holds it back for review.
        if automatic, !images.isEmpty {
            note = String(localized: "Not sent by itself: look it over, then Send.")
            return
        }
        let token = automatic ? UUID() : nil
        if let token { pending = token }
        sending = true
        error = nil
        errorOf = nil
        note = nil
        let before = session.unansweredPrompts
        let pictured = !images.isEmpty
        Task {
            defer { sending = false }
            // Its images can only have gone since the tap: the Mac was seen to have it.
            if pictured, images.isEmpty { return }
            var attempt: SessionModel.UnansweredPrompt?
            // An attempt made now (not one sent before whose answer is unknown).
            var fresh = false
            var handed = false
            var uploaded: ImageDraft.Uploaded?
            do {
                uploaded = images.isEmpty || automatic ? nil : try await images.upload(to: host)
                let ids = uploaded?.ids ?? []
                if let seen = session.promptSeen(since: before, text: text, attachments: ids, command: slash) {
                    return sent(seen, raw, uploaded)
                }
                fresh = session.unansweredPrompt(text: text, attachments: ids, command: slash) == nil
                let command = session.promptAttempt(text: text, attachments: ids, command: slash)
                attempt = command
                try await host.send(
                    .promptSend(session: session.id, text: text, attachments: ids, command: slash),
                    commandID: command.commandID, sentAt: command.sentAt,
                    handedOff: { [session] in
                        handed = true
                        session.promptHanded(command, draft: raw)
                    },
                    allowed: { [self] in
                        guard let token else { return true }
                        return pending == token && eligible() && images.isEmpty && session.draft == raw
                            && session.elsewhere == nil && !session.archived
                    })
                session.promptSettled(command)
                sent(command, raw, uploaded)
            } catch is HostConnection.NotSent {
                if let attempt, fresh { session.promptSettled(attempt) }
                note = String(localized: "Not sent by itself: look it over, then Send.")
            } catch let failed as HostConnection.CommandFailed {
                // Answered: a new instruction from now on.
                if let attempt {
                    session.promptSettled(attempt)
                    session.promptRefused(attempt)
                }
                if failed.code == "bad_attachment" {
                    // Used elsewhere, or expired: uploaded again when sent again.
                    images.forgetUploads()
                    self.error = String(localized: "The Mac couldn't use the images as uploaded. Send again to upload them anew.")
                } else {
                    self.error = failed.userText
                }
            } catch is AttachmentTransfer.Failure {
                // The chip says which, and why.
                self.error = String(localized: "An image couldn't be sent.")
            } catch {
                // Never handed to the channel: nothing the Mac could have run, unless an
                // earlier try of the same command was.
                if let attempt, fresh, !handed { session.promptSettled(attempt) }
                if let attempt, handed {
                    guard session.promptUnanswered(attempt, draft: raw, images: uploaded) else {
                        return sent(attempt, raw, uploaded)
                    }
                    errorOf = attempt.commandID
                }
                self.error = error.userText
            }
        }
    }

    /// The Mac has it. The field is locked while sending, so the draft is what was sent, unless the
    /// Mac dropped it meanwhile, which put its words back, or the screen was opened anew and has the
    /// same words for other images.
    private func sent(_ attempt: SessionModel.UnansweredPrompt, _ raw: String, _ uploaded: ImageDraft.Uploaded?) {
        if session.draft == raw, images.unchanged(since: uploaded), !session.dropped(attempt.commandID) { session.draft = "" }
        if let uploaded, !session.imagesBack(attempt.commandID) { images.clear(uploaded) }
    }
}
