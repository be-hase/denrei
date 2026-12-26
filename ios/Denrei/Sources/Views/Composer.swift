import DenreiKit
import SwiftUI

/// One rounded box: the images, the text field, and a row with + (Commands, Photos, Camera),
/// the model of a launched session, the mic, and Send. While a turn runs, Send becomes Stop
/// while nothing is written, and Add to Queue once something is: the daemon delivers the
/// instruction when the turn ends. With images, they are uploaded first, and the instruction
/// goes only over the channel. The `/` palette opens above the box.
struct Composer: View {
    @Bindable var session: SessionModel
    let host: HostConnection
    let online: Bool
    let voice: VoiceInput
    /// Counts the times hands-free mode asked to listen (after a reply was read).
    var handsFree = 0
    /// Opens a launched session's settings (the model chip).
    var openSettings: () -> Void = {}
    /// Opens a launched session's modes (the mode button).
    var openModes: () -> Void = {}
    /// Stops the running turn.
    var stop: () -> Void = {}
    /// Runs a slash command the app runs itself, with its arguments: Settings for `/model`,
    /// the daemon's built-ins, a new session for `/clear`.
    var perform: (SlashCommand, String) -> Void = { _, _ in }

    @State private var sending = false
    @State private var error: String?
    /// The instruction whose answer `error` says didn't come: once the Mac is seen to have it, that is over.
    @State private var errorOf: String?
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
    @Environment(\.displayScale) private var scale
    @Environment(\.colorScheme) private var colorScheme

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

    private var agent: Agent { session.summary.agent }

    /// The name being typed after `/`, while the palette is open.
    private var paletteQuery: String? {
        guard session.summary.status != .closed, !sending else { return nil }
        return SlashPalette.query(session.draft, agent: agent)
    }

    var body: some View {
        VStack(spacing: 8) {
            if let query = paletteQuery {
                SlashPaletteView(session: session, host: host, query: query) { choose($0) }
                    .transition(.opacity.combined(with: .move(edge: .bottom)))
            }
            box
        }
        .animation(.easeOut(duration: 0.15), value: paletteQuery == nil)
        .padding(.horizontal, TextStyles.side)
        .padding(.top, 6)
        // Above the home indicator's safe area, which the bar keeps: a small margin only.
        .padding(.bottom, 4)
        .onChange(of: paletteQuery == nil) { _, closed in
            // The list, asked for as the palette opens, and again once the Mac's is old.
            guard !closed, session.commandsStale, host.state == .online else { return }
            Task { await host.loadCommands(session) }
        }
        .dropDestination(for: ImageData.self) { dropped, _ in
            guard !sending else { return false }
            for image in dropped { images.add(image.data) }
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
        .onChange(of: session.unansweredPrompts) { _, waiting in
            guard let errorOf, !waiting.contains(where: { $0.commandID == errorOf }) else { return }
            self.errorOf = nil
            error = nil
        }
        .onChange(of: session.resendRequest) { _, request in
            guard let request else { return }
            resend(request)
        }
        // The names of the agent's models, for the chip.
        .task(id: online) {
            guard online, session.hasSettings, host.models[session.summary.agent] == nil else { return }
            await host.loadModels(session.summary.agent)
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

    /// A command chosen in the palette: one the agent runs goes into the field, to add its
    /// arguments and send; one the app runs runs now.
    private func choose(_ command: SlashCommand) {
        switch command.run {
        case .none:
            break
        case _ where SlashPalette.takesArguments(command):
            session.draft = SlashPalette.written(command, agent: agent) + " "
            focused = true
        default:
            session.draft = ""
            perform(command, "")
        }
    }

    /// What the command named in the field takes, while nothing is written after it.
    private var argumentHint: String? {
        guard let (command, args) = SlashPalette.named(session.draft, in: session.paletteCommands, agent: agent),
              command.run != .none, args.isEmpty, let hint = command.hint, !hint.isEmpty else { return nil }
        return hint
    }

    private var box: some View {
        let large = typeSize.isAccessibilitySize
        return VStack(alignment: .leading, spacing: 4) {
            if let error {
                message(error, icon: "exclamationmark.circle.fill", color: .badText)
            } else if let note {
                message(note, icon: "info.circle", color: .secondary)
            }
            HStack(alignment: .bottom, spacing: 8) {
                ImageChipsView(draft: images, locked: sending)
                PasteImageChip(draft: images).disabled(sending)
            }
            VoiceDraftView(voice: voice, errorOnly: true)
            if let hint = argumentHint {
                Text(verbatim: hint)
                    .font(.caption.monospaced())
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, 4)
                    .padding(.top, 4)
                    .accessibilityLabel(Text("Arguments: \(hint)"))
            }
            if voice.active {
                LiveDictation(voice: voice, written: session.draft)
                    .padding(.horizontal, 4)
                    .padding(.vertical, 6)
            }
            // Kept while dictating, without room, so that the keyboard stays as it was.
            TextField(placeholder, text: $session.draft, axis: .vertical)
                // At the largest text sizes, an approval above it needs the room.
                .lineLimit(1...(!large ? 8 : session.approval == nil ? 3 : 1))
                .focused($focused)
                .disabled(sending)
                .padding(.horizontal, 4)
                .padding(.vertical, voice.active ? 0 : 6)
                .frame(height: voice.active ? 0 : nil)
                .opacity(voice.active ? 0 : 1)
                .accessibilityHidden(voice.active)
            if large, session.hasSettings {
                modelChip
            }
            HStack(spacing: 2) {
                if voice.active {
                    // While dictating, the row is the dictation's: drop it, the voice, stop, send.
                    Button { voice.cancel() } label: { RoundAction(symbol: "xmark", active: false, second: true) }
                        .accessibilityLabel("Discard dictation")
                    DictationWave(voice: voice).padding(.horizontal, 6)
                } else {
                    ImageAddMenu(draft: images, commands: pristine ? { session.draft = "/"; focused = true } : nil)
                        .disabled(sending)
                    if session.hasSettings, !PermissionModes.offered(agent, listed: host.permissionModes[agent]).isEmpty {
                        ModeButton(agent: agent, mode: session.summary.launchSettings.mode ?? session.summary.launchRuns.mode, action: openModes)
                            .disabled(session.summary.launchRestarting)
                    }
                    if !large, session.hasSettings {
                        modelChip
                    }
                    Spacer(minLength: 0)
                }
                // One view all along: held down, it sees its release.
                MicButton(voice: voice, said: { take($0, sendIfSure: false) },
                          released: { take($0, sendIfSure: Settings.shared.sendAfterDictation) }, stops: true)
                    .disabled(sending)
                if voice.active {
                    Button(action: sendDictation) {
                        RoundAction(symbol: "arrow.up", active: online && voice.state == .listening)
                    }
                    .disabled(!online || voice.state != .listening)
                    .accessibilityLabel("Stop dictation and send")
                } else {
                    trailingButton
                }
            }
            .font(.title3)
            .foregroundStyle(.secondary)
        }
        .padding(.horizontal, 8)
        .padding(.top, 6)
        .padding(.bottom, 2)
        // A soft fill on the page, not a box on a bar; in light mode a faint edge too, as the
        // fill alone is close to white.
        .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 22))
        .overlay {
            if colorScheme == .light {
                RoundedRectangle(cornerRadius: 22).strokeBorder(Color.primary.opacity(0.08), lineWidth: 1 / scale)
            }
        }
        .contentShape(RoundedRectangle(cornerRadius: 22))
        .onTapGesture { if !sending { focused = true } }
    }

    /// What went wrong, or why dictation waited: one line at the top of the box.
    private func message(_ text: String, icon: String, color: Color) -> some View {
        Label {
            Text(text).foregroundStyle(.secondary)
        } icon: {
            Image(systemName: icon).foregroundStyle(color)
        }
        .font(.caption)
        .padding(.horizontal, 4)
        .padding(.top, 4)
    }

    /// A launched session's model and effort, as quiet text with a chevron; tapping opens its
    /// settings. Its mode is the button beside it.
    private var modelChip: some View {
        let s = session.summary
        let label = Self.modelLabel(settings: s.launchSettings, replying: s.launchModel, effort: s.launchRuns.effort,
                                    atMac: s.launchHeld == "mac", agent: s.agent, catalog: host.models[s.agent] ?? [])
        return Button(action: openSettings) {
            // The effort goes first when the row is narrow, then the name is shortened.
            ViewThatFits(in: .horizontal) {
                chipLabel(label.name, effort: label.effort, restarting: s.launchRestarting)
                chipLabel(label.name, effort: nil, restarting: s.launchRestarting)
            }
            .font(.subheadline)
            .foregroundStyle(.secondary)
            .padding(.horizontal, 6)
            .frame(minHeight: 44)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .dynamicTypeSize(...DynamicTypeSize.accessibility2)
        .disabled(s.launchRestarting)
        .accessibilityLabel("AI Model")
        .accessibilityValue(label.effort.map { String(localized: "\(label.name), effort \($0)") } ?? label.name)
        .accessibilityHint("Opens the session's settings")
    }

    private func chipLabel(_ name: String, effort: String?, restarting: Bool) -> some View {
        HStack(spacing: 4) {
            if restarting { ProgressView().controlSize(.mini) }
            Text(verbatim: name).lineLimit(1)
            if let effort { Text(verbatim: effort).foregroundStyle(.tertiary).lineLimit(1) }
            Image(systemName: "chevron.down").font(.caption2.weight(.semibold)).foregroundStyle(.tertiary)
        }
    }

    /// What the chip says: the model set, by its catalog name (its id until the catalog is
    /// loaded). None set, or while the conversation is open at the Mac, which has settings of its
    /// own: the model it runs with (`replying`), or "Default" until the Mac says. The
    /// catalog's default isn't it: Claude Code's configuration on the Mac may name another. For
    /// Codex on a Mac that doesn't say, the catalog's default or first, which it runs unless its
    /// configuration names another. An alias set (`opus`) isn't in the catalog, and is shown as
    /// the model it stands for. The effort set, the one it runs with (`effort`), or the model's
    /// default one when known.
    static func modelLabel(settings: LaunchSettings, replying: String? = nil, effort: String? = nil, atMac: Bool = false,
                           agent: Agent, catalog: [AgentModel]) -> (name: String, effort: String?) {
        let entry: AgentModel?
        if let model = settings.model {
            entry = catalog.first { $0.model == model }
        } else {
            entry = agent == .codex ? AgentModel.defaultModel(in: catalog) ?? catalog.first : nil
        }
        let alias = entry == nil && settings.model.map { replying?.contains($0) == true } == true
        if let replying, atMac || settings.model == nil || alias {
            // Its effort there isn't known.
            return (AgentModel.name(ofReplying: replying, in: catalog),
                    atMac ? nil : (settings.effort ?? effort).map(SettingsDraft.effortName))
        }
        let name = entry?.name ?? settings.model ?? String(localized: "Default", comment: "Launch settings")
        return (name, (settings.effort ?? effort ?? entry?.defaultEffort).map(SettingsDraft.effortName))
    }

    /// Send; Stop while a turn runs and nothing is written; Add to Queue once something is.
    /// Only Send and Stop are filled, in the accent color, and Send only when there is
    /// something to send.
    @ViewBuilder private var trailingButton: some View {
        let turn = session.summary.turn
        if sending {
            ProgressView().frame(minWidth: 44, minHeight: 44)
                .accessibilityLabel("Send")
                .accessibilityValue(String(localized: "Sending"))
        } else if online, pristine, !voice.active, session.stoppable {
            Button(action: stop) {
                RoundAction(symbol: "stop.fill", active: true)
            }
            .accessibilityLabel("Stop")
        } else if online, pristine, !voice.active, turn == .stopping {
            ProgressView().frame(minWidth: 44, minHeight: 44)
                .accessibilityLabel("Stopping…")
        } else if queues {
            // A word, not a symbol: a plus would read as attaching, and the placeholder that
            // says "queue" is gone once something is typed. As tall as the round Send, so the
            // row doesn't move when the turn starts or ends.
            Button("Add to Queue") { submit() }
                .font(.subheadline.weight(.semibold))
                // On one line: the model chip gives way first.
                .lineLimit(1)
                .fixedSize()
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
                RoundAction(symbol: "arrow.up", active: canSend)
            }
            .disabled(!canSend)
            .accessibilityLabel("Send")
        }
    }

    /// Send Again on a refused instruction's row: its text, sent as a new instruction. Only
    /// into an empty composer, so nothing written is lost or sent with it.
    private func resend(_ request: ResendRequest) {
        guard pristine, !sending, online else {
            session.resendRequest = nil
            return
        }
        session.resending(request)
        session.draft = request.text
        submit()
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

    /// Send while dictating: stops, and sends what was said with what was written. Discarded
    /// before the last words were recognized, nothing is sent.
    private func sendDictation() {
        Task {
            guard await voice.stopToSend({ session.draft = session.draft.appending(dictation: $0) }) else { return }
            if canSend { submit() }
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
                guard let text = await voice.stop(), !text.isEmpty else { return }
                take(text, sendIfSure: true)
            }
        }
        Task { await voice.start(language: Settings.shared.voiceLanguage, watchSilence: true) }
    }

    /// Nothing written or added.
    private var pristine: Bool {
        session.draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && images.isEmpty
    }

    /// While a turn runs, what is sent waits for it to end, and while the conversation is open
    /// at the Mac, for it to be closed there; a command the app or the daemon runs now doesn't
    /// (`/btw`, `/copy`).
    private var queues: Bool {
        (session.summary.turn != .idle || session.openAtMac) && !runsNow
    }

    /// The field names a command that runs now rather than being sent to the agent.
    private var runsNow: Bool {
        guard let (command, _) = SlashPalette.named(session.draft, in: session.paletteCommands, agent: agent)
        else { return false }
        return [.daemon, .settings, .newSession].contains(command.run)
    }

    private var placeholder: LocalizedStringKey {
        if host.state != .online { return "Not Connected" }
        if session.summary.section == .ended { return "Ended" }
        if !online { return "Not Connected" }
        if session.elsewhere != nil { return "Instruction for the copy" }
        return queues ? "Instruction to queue" : "Type an instruction"
    }

    private var text: String { session.draft.trimmingCharacters(in: .whitespacesAndNewlines) }

    private var canSend: Bool {
        // While another Codex has the conversation, what is written goes with a copy of it
        // (`ElsewhereBanner`). An archived one takes nothing.
        online && (session.elsewhere == nil && !session.archived || runsNow) && !sending && images.sendable && (!text.isEmpty || !images.isEmpty)
    }

    /// Sends the composer's instruction. Sent again unchanged after an unknown outcome, it
    /// keeps its command id, so the Mac runs it once. `automatic`: dictation sending itself,
    /// which goes only if still `eligible()` when handed to the channel.
    func submit(automatic: Bool = false) {
        let raw = session.draft
        let typed = self.text
        guard canSend else { return }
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
        let token = automatic ? shown.begin() : nil
        if automatic, !images.isEmpty {
            note = String(localized: "Not sent by itself: look it over, then Send.")
            return
        }
        sending = true
        // The keyboard makes room for what comes of it.
        focused = false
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
                    handedOff: {
                        handed = true
                        session.promptHanded(command, draft: raw)
                    },
                    allowed: {
                        guard let token else { return true }
                        return shown.valid(token) && eligible() && images.isEmpty && session.draft == raw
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

    /// The Mac has it. The field is locked while sending, so the draft is what was sent (unless
    /// the Mac dropped it meanwhile, which put its words back).
    private func sent(_ attempt: SessionModel.UnansweredPrompt, _ raw: String, _ uploaded: ImageDraft.Uploaded?) {
        if session.draft == raw, !session.dropped(attempt.commandID) { session.draft = "" }
        if let uploaded, !session.imagesBack(attempt.commandID) { images.clear(uploaded) }
    }
}

/// The composer's Send or Stop: a circle filled with the accent color while it can act, and
/// a quiet one while it can't (nothing written yet).
struct RoundAction: View {
    let symbol: String
    let active: Bool
    /// Not the main action, but one that can be used: plain on the quiet circle.
    var second = false
    @ScaledMetric(relativeTo: .body) private var size: CGFloat = 32

    var body: some View {
        Image(systemName: symbol)
            .font(.body.weight(.bold))
            .foregroundStyle(active ? AnyShapeStyle(.white) : second ? AnyShapeStyle(.primary) : AnyShapeStyle(.tertiary))
            .frame(width: size, height: size)
            .background(active ? AnyShapeStyle(.tint) : AnyShapeStyle(.fill.tertiary), in: Circle())
            .iconButtonSize()
    }
}

/// Behind the composer and what is above it: the page's own color, faded in at the top so the
/// timeline goes under it softly, and down through the home indicator's area.
struct ComposerBackdrop: View {
    var body: some View {
        VStack(spacing: 0) {
            LinearGradient(colors: [Color(.systemBackground).opacity(0), Color(.systemBackground)],
                           startPoint: .top, endPoint: .bottom)
                .frame(height: 16)
            Color(.systemBackground)
        }
        .padding(.top, -16)
        .ignoresSafeArea(edges: .bottom)
        .allowsHitTesting(false)
    }
}
