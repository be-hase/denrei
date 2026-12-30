import DenreiKit
import SwiftUI

/// One rounded box: one line until its field is tapped, with + (Commands, Photos, Camera), the
/// field and the mic. Then the images, the field, and a row with +, the model of a launched
/// session, the mic, and Send. While a turn runs, Send becomes Stop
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

    @State private var composing: Composing
    /// The composer is on screen.
    @State private var shown = Shown()
    @FocusState private var focused: Bool
    @Environment(AppLock.self) private var lock
    @Environment(\.scenePhase) private var scenePhase
    @Environment(AppModel.self) private var model
    @Environment(\.dynamicTypeSize) private var typeSize
    @Environment(\.displayScale) private var scale
    @Environment(\.colorScheme) private var colorScheme

    private final class Shown { var value = false }

    init(
        session: SessionModel, host: HostConnection, online: Bool, voice: VoiceInput, handsFree: Int = 0,
        openSettings: @escaping () -> Void = {}, openModes: @escaping () -> Void = {}, stop: @escaping () -> Void = {},
        perform: @escaping (SlashCommand, String) -> Void = { _, _ in }
    ) {
        self.session = session
        self.host = host
        self.online = online
        self.voice = voice
        self.handsFree = handsFree
        self.openSettings = openSettings
        self.openModes = openModes
        self.stop = stop
        self.perform = perform
        _composing = State(initialValue: Composing(session: session, host: host))
    }

    private var images: ImageDraft { session.images }

    private var agent: Agent { session.summary.agent }

    private var sending: Bool { composing.sending }
    private var paletteQuery: String? { composing.paletteQuery }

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
            guard !closed else { return }
            Task { await host.loadCommands(session, old: true) }
        }
        .dropDestination(for: ImageData.self) { dropped, _ in
            guard !sending else { return false }
            for image in dropped { images.add(image.data) }
            return !dropped.isEmpty
        }
        .onChange(of: handsFree) { _, _ in listenHandsFree() }
        .onChange(of: voice.active) { _, active in
            if active { composing.dictationBegan() }
        }
        .onChange(of: voice.leftover) { _, _ in
            // Cut short: what was heard, to review.
            if let heard = voice.takeLeftover() { session.draft = session.draft.appending(dictation: heard) }
        }
        // The keyboard makes room for what comes of it.
        .onChange(of: sending) { _, sending in if sending { focused = false } }
        .onChange(of: session.resendRequest) { _, request in
            guard let request else { return }
            composing.resend(request)
        }
        // The names of the agent's models, for the chip.
        .task(id: online) {
            guard online, session.may.settings, host.models[session.summary.agent] == nil else { return }
            await host.loadModels(session.summary.agent)
        }
        .onAppear {
            shown.value = true
            composing.open()
            composing.perform = perform
            composing.eligible = { [shown, lock] in
                UIApplication.shared.applicationState == .active && !lock.locked && shown.value
            }
        }
        .onDisappear {
            shown.value = false
            composing.revoke()
        }
        // A send that happens by itself waits for nothing once the app leaves the front.
        .onChange(of: scenePhase) { _, phase in if phase != .active { composing.revoke() } }
        .onChange(of: lock.locked) { _, _ in composing.revoke() }
    }

    /// A command chosen in the palette: one the agent runs goes into the field, to add its
    /// arguments and send; one the app runs runs now.
    private func choose(_ command: SlashCommand) {
        switch command.run {
        case .none:
            break
        case _ where command.takesArguments:
            session.draft = command.written + " "
            focused = true
        default:
            session.draft = ""
            perform(command, "")
        }
    }

    private var box: some View {
        let large = typeSize.isAccessibilitySize
        return VStack(alignment: .leading, spacing: 4) {
            if let error = composing.error {
                message(error, icon: "exclamationmark.circle.fill", color: .badText)
            } else if let note = composing.note {
                message(note, icon: "info.circle", color: .secondary)
            }
            if !oneLine {
                HStack(alignment: .bottom, spacing: 8) {
                    ImageChipsView(draft: images, locked: sending)
                    PasteImageChip(draft: images).disabled(sending)
                }
            }
            VoiceDraftView(voice: voice, errorOnly: true)
            if let hint = session.typed?.hint {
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
            ComposerRows(oneLine: oneLine) {
                // Kept while dictating, without room, so that the keyboard stays as it was.
                TextField(composing.placeholder, text: $session.draft, axis: .vertical)
                    // At the largest text sizes, an approval above it needs the room.
                    .lineLimit(1...(oneLine ? 1 : !large ? 8 : session.approval == nil ? 3 : 1))
                    .focused($focused)
                    // Not before the keyboard is closed: a field disabled while it is written in takes
                    // the focus back once enabled, and the keyboard opens again.
                    .disabled(sending && !focused)
                    .padding(.horizontal, 4)
                    .padding(.vertical, voice.active ? 0 : 6)
                    .frame(height: voice.active ? 0 : nil)
                    .opacity(voice.active ? 0 : 1)
                    .accessibilityHidden(voice.active)
                    .composerPart(.field)
                if large, !oneLine, session.may.settings {
                    modelChip.composerPart(.line)
                }
                if voice.active {
                    // While dictating, the row is the dictation's: drop it, the voice, stop, send.
                    Button { voice.cancel() } label: { RoundAction(symbol: "xmark", active: false, second: true) }
                        .accessibilityLabel("Discard dictation")
                        .composerPart(.lead)
                    DictationWave(voice: voice).padding(.horizontal, 6)
                        .composerPart(.middle)
                } else {
                    ImageAddMenu(draft: images, videoBytes: host.videoBytes, commands: composing.pristine ? { session.draft = "/"; focused = true } : nil)
                        .disabled(sending)
                        .composerPart(.lead)
                    if !oneLine {
                        HStack(spacing: 2) {
                            if session.may.settings, PermissionModes.offered(agent, listed: host.permissionModes[agent]).contains(where: { $0.id != nil }) {
                                ModeButton(agent: agent, mode: session.summary.launchSettings.mode ?? session.runs.mode, action: openModes)
                                    .disabled(session.summary.launchRestarting)
                            }
                            if !large, session.may.settings {
                                modelChip
                            }
                            Spacer(minLength: 0)
                        }
                        .composerPart(.middle)
                    }
                }
                // One view all along: held down, it sees its release.
                MicButton(voice: voice, said: { take($0, sendIfSure: false) },
                          released: { take($0, sendIfSure: Settings.shared.sendAfterDictation) }, stops: true)
                    .disabled(sending)
                    .composerPart(.mic)
                if voice.active {
                    Button(action: sendDictation) {
                        RoundAction(symbol: "arrow.up", active: online && voice.state == .listening)
                    }
                    .disabled(!online || voice.state != .listening)
                    .accessibilityLabel("Stop dictation and send")
                    .composerPart(.action)
                } else if !oneLine || online && (session.stoppable || session.summary.turn == .stopping) {
                    // In one line there is nothing to send: only a turn to stop.
                    Group { trailingButton }.composerPart(.action)
                }
            }
        }
        .padding(.horizontal, 8)
        .padding(.top, oneLine ? 2 : 6)
        .padding(.bottom, 2)
        // A soft fill on the page, not a box on a bar; in light mode a faint edge too, as the
        // fill alone is close to white.
        .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: corner))
        .overlay {
            if colorScheme == .light {
                RoundedRectangle(cornerRadius: corner).strokeBorder(Color.primary.opacity(0.08), lineWidth: 1 / scale)
            }
        }
        .contentShape(RoundedRectangle(cornerRadius: corner))
        .onTapGesture { if !sending { focused = true } }
        .animation(.easeOut(duration: 0.15), value: oneLine)
    }

    /// Until the field is tapped, with nothing in it or to say: the conversation has the room.
    private var oneLine: Bool {
        !focused && !sending && !voice.active && voice.error == nil && session.draft.isEmpty && images.isEmpty
            && composing.error == nil && composing.note == nil
    }

    private var corner: CGFloat { oneLine ? 24 : 22 }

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
        let label = ModelLabel.of(s.launchSettings, replying: session.replying, running: session.runs.effort,
                                  atMac: session.held == "mac", agent: s.agent, catalog: host.models[s.agent] ?? [])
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

    /// Send; Stop while a turn runs and nothing is written; Add to Queue once something is.
    /// Only Send and Stop are filled, in the accent color, and Send only when there is
    /// something to send.
    @ViewBuilder private var trailingButton: some View {
        let turn = session.summary.turn
        if sending {
            ProgressView().frame(minWidth: 44, minHeight: 44)
                .accessibilityLabel("Send")
                .accessibilityValue(String(localized: "Sending"))
        } else if online, composing.pristine, !voice.active, session.stoppable {
            Button(action: stop) {
                RoundAction(symbol: "stop.fill", active: true)
            }
            .accessibilityLabel("Stop")
        } else if online, composing.pristine, !voice.active, turn == .stopping {
            ProgressView().frame(minWidth: 44, minHeight: 44)
                .accessibilityLabel("Stopping…")
        } else if composing.queues {
            // A word, not a symbol: a plus would read as attaching, and the placeholder that
            // says "queue" is gone once something is typed. As tall as the round Send, so the
            // row doesn't move when the turn starts or ends.
            Button("Add to Queue") { composing.submit() }
                .font(.subheadline.weight(.semibold))
                // On one line: the model chip gives way first.
                .lineLimit(1)
                .fixedSize()
                .buttonStyle(.borderedProminent)
                .buttonBorderShape(.capsule)
                .controlSize(.small)
                .frame(minHeight: 44)
                .dynamicTypeSize(...DynamicTypeSize.accessibility1)
                .disabled(!composing.canSend)
        } else {
            Button {
                composing.submit()
            } label: {
                RoundAction(symbol: "arrow.up", active: composing.canSend)
            }
            .disabled(!composing.canSend)
            .accessibilityLabel("Send")
        }
    }

    private func take(_ text: String, sendIfSure: Bool) {
        composing.take(text, sendIfSure: sendIfSure, sure: voice.lastStopSendable)
    }

    /// Send while dictating: stops, and sends what was said with what was written. Discarded
    /// before the last words were recognized, nothing is sent.
    private func sendDictation() {
        Task {
            guard await voice.stopToSend({ session.draft = session.draft.appending(dictation: $0) }) else { return }
            composing.submit()
        }
    }

    /// After a reply was read: listen, and send what is said once the speaker pauses. Only
    /// with nothing else in the composer, so that only what was said is sent.
    private func listenHandsFree() {
        guard online, !sending, !voice.active, composing.pristine else { return }
        voice.onSilence = { [weak voice] in
            guard let voice else { return }
            Task {
                guard let text = await voice.stop(), !text.isEmpty else { return }
                take(text, sendIfSure: true)
            }
        }
        Task { await voice.start(language: Settings.shared.voiceLanguage, watchSilence: true) }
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

/// What an ended session's composer still has, while **Resume** is in its place.
struct UnsentView: View {
    let session: SessionModel
    @State private var copied = false

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text("Unsent Instruction").font(.footnote).foregroundStyle(.secondary)
                Spacer()
                if !session.draft.isEmpty {
                    Button(copied ? "Copied" : "Copy") {
                        UIPasteboard.general.string = session.draft
                        copied = true
                    }
                    .font(.footnote)
                }
            }
            ImageChipsView(draft: session.images, locked: true)
            if !session.draft.isEmpty {
                Text(session.draft).lineLimit(4).frame(maxWidth: .infinity, alignment: .leading)
            }
            Text("Resume to edit and send it.").font(.footnote).foregroundStyle(.secondary)
        }
        .padding(12)
        .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 20))
        .padding(.top, 8)
        .onChange(of: session.draft) { copied = false }
    }
}
