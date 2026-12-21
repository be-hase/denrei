import DenreiKit
import SwiftUI

/// The text field, the images, and Send. While a turn runs, Send becomes Queue (a capsule
/// with the word, and the field's placeholder says so too): the daemon
/// delivers the instruction when the turn ends. With images, they are uploaded first, and
/// the instruction goes only over the channel.
struct Composer: View {
    @Bindable var session: SessionModel
    let host: HostConnection
    let online: Bool
    let voice: VoiceInput
    /// Counts the times hands-free mode asked to listen (after a reply was read).
    var handsFree = 0

    @State private var sending = false
    @State private var error: String?
    /// Why dictation wasn't sent by itself.
    @State private var note: String?
    /// The composer was empty when dictation started: only then may it be sent by itself.
    @State private var emptyAtDictation = false
    @State private var shown = Shown()
    @FocusState private var focused: Bool
    @Environment(AppLock.self) private var lock
    @Environment(\.scenePhase) private var scenePhase
    @Environment(AppModel.self) private var model
    @Environment(\.dynamicTypeSize) private var typeSize

    /// Whether the composer is on screen, and the send that happens by itself, if one is on
    /// its way: given up once the composer leaves the screen, the app the front, or the lock
    /// closes.
    private final class Shown {
        var value = false
        private(set) var pending: UUID?
        func begin() -> UUID {
            let id = UUID()
            pending = id
            return id
        }
        func valid(_ id: UUID) -> Bool { pending == id }
        func revoke() { pending = nil }
    }

    private var images: ImageDraft { session.images }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let error {
                Text(error).font(.caption).foregroundStyle(Color.badText)
            } else if let note {
                Text(note).font(.caption).foregroundStyle(.secondary)
            }
            ImageChipsView(draft: images, locked: sending)
            VoiceDraftView(voice: voice)
            TextField(placeholder, text: $session.draft, axis: .vertical)
                // At the largest text sizes, an approval above it needs the room.
                .lineLimit(1...(!typeSize.isAccessibilitySize ? 8 : session.approval == nil ? 3 : 1))
                .focused($focused)
                .disabled(sending)
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
                // A field, not a disabled one: the page's own colour, outlined, on the bar.
                .background(Color(.systemBackground), in: RoundedRectangle(cornerRadius: 18))
                .overlay(RoundedRectangle(cornerRadius: 18).stroke(Color(.separator)))
            HStack(spacing: 4) {
                ImageSourceButtons(draft: images)
                    .disabled(sending)
                MicButton(voice: voice) { take($0, sendIfSure: Settings.shared.sendAfterDictation) }
                    .disabled(sending)
                Spacer()
                sendButton
            }
            .font(.title3)
        }
        .padding(.horizontal)
        .padding(.vertical, 8)
        .dropDestination(for: ImageData.self) { dropped, _ in
            guard !sending else { return false }
            for image in dropped.prefix(images.remaining) { images.add(image.data) }
            return !dropped.isEmpty
        }
        .onChange(of: handsFree) { _, _ in listenHandsFree() }
        .onChange(of: voice.active) { _, active in
            if active {
                emptyAtDictation = pristine
                note = nil
            }
        }
        .onChange(of: voice.leftover) { _, _ in
            // Cut short: what was heard, to review.
            if let heard = voice.takeLeftover() { session.draft = session.draft.appending(dictation: heard) }
        }
        .onAppear { shown.value = true }
        .onDisappear {
            shown.value = false
            shown.revoke()
        }
        // A send that happens by itself waits for nothing once the app leaves the front.
        .onChange(of: scenePhase) { _, phase in if phase != .active { shown.revoke() } }
        .onChange(of: lock.locked) { _, _ in shown.revoke() }
    }

    @ViewBuilder private var sendButton: some View {
        if queues, !sending {
            // A word, not a symbol: a plus would read as attaching, and the placeholder that
            // says "queue" is gone once something is typed. As tall as the round Send, so the
            // row doesn't move when the turn starts or ends.
            Button("Queue") { submit() }
                .font(.subheadline.weight(.semibold))
                .buttonStyle(.borderedProminent)
                .buttonBorderShape(.capsule)
                .controlSize(.small)
                .frame(minHeight: 44)
                .dynamicTypeSize(...DynamicTypeSize.accessibility1)
                .disabled(!canSend)
        } else {
            Button {
                submit()
            } label: {
                if sending {
                    ProgressView().frame(minWidth: 44, minHeight: 44)
                } else {
                    Image(systemName: "arrow.up.circle.fill").font(.title).iconButtonSize()
                }
            }
            .disabled(!canSend)
            .accessibilityLabel(queues ? "Queue" : "Send")
            .accessibilityValue(sending ? String(localized: "Sending") : "")
        }
    }

    /// Dictation done: into the composer, and sent at once when that is wanted and safe: the
    /// composer held nothing else, the words are whole and sure, and the app is in front,
    /// unlocked, with this session shown. Otherwise it waits for Send.
    private func take(_ text: String, sendIfSure: Bool) {
        let alone = emptyAtDictation && pristine
        session.draft = session.draft.appending(dictation: text)
        guard sendIfSure else { return }
        if alone, voice.lastStopSendable, eligible() {
            submit(automatic: true)
        } else {
            note = String(localized: "Not sent by itself: look it over, then Send.")
        }
    }

    /// A send that happens by itself may still go: checked again as it is handed to the channel.
    private func eligible() -> Bool {
        UIApplication.shared.applicationState == .active && !lock.locked && shown.value
    }

    /// After a reply was read: listen, and send what is said once the speaker pauses. Only
    /// with nothing else in the composer, so that only what was said is sent.
    private func listenHandsFree() {
        guard online, !sending, !voice.active, pristine else { return }
        voice.onSilence = { [weak voice] in
            guard let voice else { return }
            Task {
                let text = await voice.stop()
                guard !text.isEmpty else { return }
                take(text, sendIfSure: true)
            }
        }
        Task { await voice.start(language: Settings.shared.voiceLanguage, watchSilence: true) }
    }

    /// Nothing written or added.
    private var pristine: Bool {
        session.draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && images.isEmpty
    }

    private var queues: Bool {
        session.summary.turn != .idle
    }

    private var placeholder: LocalizedStringKey {
        if !online { return "Not Connected" }
        return queues ? "Instruction to queue" : "Type an instruction"
    }

    private var text: String { session.draft.trimmingCharacters(in: .whitespacesAndNewlines) }

    private var canSend: Bool {
        online && !sending && images.sendable && (!text.isEmpty || !images.isEmpty)
    }

    /// Sends the composer's instruction. Sent again unchanged after an unknown outcome, it
    /// keeps its command id, so the Mac runs it once. `automatic`: dictation sending itself,
    /// which goes only if still `eligible()` when handed to the channel.
    func submit(automatic: Bool = false) {
        let raw = session.draft
        let text = self.text
        guard canSend else { return }
        // By itself: only the words, as they are now. Anything added before it goes (a photo
        // pasted meanwhile, an edit) holds it back for review.
        let token = automatic ? shown.begin() : nil
        if automatic, !images.isEmpty {
            note = String(localized: "Not sent by itself: look it over, then Send.")
            return
        }
        sending = true
        error = nil
        note = nil
        Task {
            defer { sending = false }
            var attempt: SessionModel.UnansweredPrompt?
            // An attempt made now (not one sent before whose answer is unknown).
            var fresh = false
            var handed = false
            do {
                let uploaded = images.isEmpty || automatic ? nil : try await images.upload(to: host)
                let ids = uploaded?.ids ?? []
                fresh = session.unansweredPrompt.map { $0.text != text || $0.attachments != ids } ?? true
                let command = session.promptAttempt(text: text, attachments: ids)
                attempt = command
                try await host.send(
                    .promptSend(session: session.id, text: text, attachments: ids),
                    commandID: command.commandID, sentAt: command.sentAt,
                    handedOff: {
                        handed = true
                        session.promptHanded(command)
                    },
                    allowed: {
                        guard let token else { return true }
                        return shown.valid(token) && eligible() && images.isEmpty && session.draft == raw
                    })
                session.promptSettled(command)
                // The field is locked while sending, so the draft is what was sent (unless the
                // Mac dropped it meanwhile, which put its words back).
                if session.draft == raw, !session.dropped(command.commandID) { session.draft = "" }
                if let uploaded { images.clear(uploaded) }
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
                if let attempt, handed { session.promptUnanswered(attempt) }
                self.error = error.userText
            }
        }
    }
}
