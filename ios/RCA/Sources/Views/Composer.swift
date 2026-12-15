import RCAKit
import SwiftUI

/// The text field, the images, and Send. While a turn runs, Send says Queue: the daemon
/// delivers the instruction when the turn ends. With images, they are uploaded first, and
/// the instruction goes only over the channel.
struct Composer: View {
    @Bindable var session: SessionModel
    let host: HostConnection
    let online: Bool
    let voice: VoiceInput
    /// Counts the times hands-free mode asked to listen (after a reply was read).
    var handsFree = 0
    /// Sends the text with the ids of the images uploaded.
    let send: (String, [String]) async throws -> Void

    @State private var sending = false
    @State private var error: String?
    @FocusState private var focused: Bool

    private var images: ImageDraft { session.images }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let error {
                Text(error).font(.caption).foregroundStyle(.red)
            }
            ImageChipsView(draft: images, locked: sending)
            VoiceDraftView(voice: voice)
            TextField(online ? "Instruction" : "Not connected", text: $session.draft, axis: .vertical)
                .lineLimit(1...8)
                .focused($focused)
                .disabled(sending)
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
                .background(.fill.tertiary, in: RoundedRectangle(cornerRadius: 18))
            HStack(spacing: 16) {
                ImageSourceButtons(draft: images)
                    .disabled(sending)
                MicButton(voice: voice) { take($0, send: Settings.shared.sendAfterDictation) }
                    .disabled(sending)
                Spacer()
                Button {
                    submit()
                } label: {
                    if sending {
                        ProgressView()
                    } else if queues {
                        Text("Queue").bold()
                    } else {
                        Image(systemName: "arrow.up.circle.fill").font(.title)
                    }
                }
                .disabled(!canSend)
                .accessibilityLabel(queues ? "Queue" : "Send")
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
    }

    /// Dictation done: into the composer to review, or sent at once.
    private func take(_ text: String, send now: Bool) {
        session.draft = session.draft.appending(dictation: text)
        if now { submit() }
    }

    /// After a reply was read: listen, and send what is said once the speaker pauses. Only
    /// with nothing else in the composer, so that only what was said is sent.
    private func listenHandsFree() {
        guard online, !sending, !voice.active, pristine else { return }
        voice.onSilence = { [voice] in
            Task {
                let text = await voice.stop()
                guard !text.isEmpty else { return }
                // Typed or added meanwhile, or the headphones gone: to review instead.
                take(text, send: pristine && AudioRoute.headphones)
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

    private var text: String { session.draft.trimmingCharacters(in: .whitespacesAndNewlines) }

    private var canSend: Bool {
        online && !sending && images.sendable && (!text.isEmpty || !images.isEmpty)
    }

    func submit() {
        let raw = session.draft
        let text = self.text
        guard canSend else { return }
        sending = true
        error = nil
        Task {
            defer { sending = false }
            do {
                let uploaded = images.isEmpty ? nil : try await images.upload(to: host)
                try await send(text, uploaded?.ids ?? [])
                // The field is locked while sending, so the draft is what was sent.
                if session.draft == raw { session.draft = "" }
                if let uploaded { images.clear(uploaded) }
            } catch let failed as HostConnection.CommandFailed where failed.code == "bad_attachment" {
                // Used elsewhere, or expired: uploaded again when sent again.
                images.forgetUploads()
                self.error = String(localized: "The Mac couldn't use the images as uploaded. Send again to upload them anew.")
            } catch is AttachmentTransfer.Failure {
                // The chip says which, and why.
                self.error = String(localized: "An image couldn't be sent.")
            } catch {
                self.error = String(describing: error)
            }
        }
    }
}
