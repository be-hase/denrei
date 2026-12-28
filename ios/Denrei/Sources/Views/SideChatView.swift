import DenreiKit
import SwiftUI

/// Side Chat: questions beside the session's conversation, which never sees them, also while a
/// turn runs.
struct SideChatSheet: View {
    let host: HostConnection
    let session: SessionModel
    /// The words of the session's project, for dictation.
    let vocabulary: [String]
    @State private var voice = VoiceInput()
    @State private var error: String?
    @FocusState private var focused: Bool
    @Environment(\.dismiss) private var dismiss

    /// What the chat shows, and how many questions were asked here.
    private struct Shown: Equatable {
        var exchanges: [SideChat.Exchange]
        var asked: Int
    }

    private var side: SideChat { session.side }
    private var online: Bool { host.state == .online && session.section != .ended }

    var body: some View {
        NavigationStack {
            ScrollViewReader { proxy in
                ScrollView {
                    VStack(alignment: .leading, spacing: TextStyles.blockSpacing) {
                        if side.exchanges.isEmpty {
                            SideChatIntro(agent: session.summary.agent)
                        }
                        ForEach(side.exchanges) { exchange in
                            SideExchangeRow(exchange: exchange, canAsk: online && side.asking == nil,
                                            again: { again(exchange) }, quote: { quote($0) })
                        }
                        Color.clear.frame(height: 0).id(Self.end)
                    }
                    .padding(.horizontal, TextStyles.side)
                    .padding(.vertical)
                }
                .defaultScrollAnchor(side.exchanges.isEmpty ? .top : .bottom)
                .scrollDismissesKeyboard(.interactively)
                .modifier(FollowsEnd(shown: Shown(exchanges: side.exchanges, asked: side.asked), end: Self.end, proxy: proxy) {
                    $0.asked != $1.asked
                })
            }
            .safeAreaInset(edge: .bottom, spacing: 0) {
                SideComposer(session: session, online: online, ended: session.section == .ended, voice: voice,
                             focused: $focused, ask: ask, stop: stop)
                    .background(alignment: .top) { ComposerBackdrop() }
            }
            .navigationTitle("Side Chat")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .principal) {
                    // Always in sight, however far the chat goes.
                    VStack(spacing: 0) {
                        Text("Side Chat").font(.headline)
                        Text("The main conversation doesn't see this.")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                            .minimumScaleFactor(0.8)
                    }
                    .lineLimit(1)
                    .dynamicTypeSize(...DynamicTypeSize.xxLarge)
                    .accessibilityElement(children: .combine)
                    .accessibilityAddTraits(.isHeader)
                }
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close", systemImage: "xmark") { dismiss() }
                }
                ToolbarItem(placement: .primaryAction) {
                    Button("New Side Chat", systemImage: "square.and.pencil", action: clear)
                        .disabled(side.exchanges.isEmpty || side.clearing != nil || host.state != .online)
                }
            }
        }
        .presentationDetents([.medium, .large])
        .presentationBackground(Color(.systemBackground))
        .onAppear {
            side.shown = true
            voice.vocabulary = vocabulary
            focused = side.exchanges.isEmpty
        }
        .onDisappear {
            side.shown = false
            quiet()
        }
        .alert("Couldn't do that", isPresented: Binding(get: { error != nil }, set: { if !$0 { error = nil } })) {
            Button("OK") {}
        } message: {
            Text(error ?? "")
        }
    }

    private func ask(_ question: String) {
        side.draft = ""
        host.ask(question, beside: session)
    }

    private func again(_ exchange: SideChat.Exchange) {
        side.remove(exchange.id)
        host.ask(exchange.question, beside: session)
    }

    private func stop() {
        Task {
            do { try await host.stopAsking(beside: session) } catch { self.error = error.words().text }
        }
    }

    private func clear() {
        Task {
            do {
                try await host.clearSideChat(of: session)
                focused = true
            } catch {
                self.error = error.words().text
            }
        }
    }

    /// Puts an answer into the session's composer, for the conversation to know it.
    private func quote(_ answer: String) {
        let written = session.draft.trimmingCharacters(in: .whitespacesAndNewlines)
        session.draft = (written.isEmpty ? "" : written + "\n\n") + SideChat.quote(answer)
        dismiss()
    }

    /// What was heard so far stays, in the field, to look at.
    private func quiet() {
        let heard = voice.draft.trimmingCharacters(in: .whitespacesAndNewlines)
        if voice.active, !heard.isEmpty { side.draft = side.draft.appending(dictation: heard) }
        voice.cancel()
    }

    private static let end = "end"
}

/// What a side chat is, before anything is asked in one.
private struct SideChatIntro: View {
    let agent: Agent

    var body: some View {
        VStack(spacing: 8) {
            Image(systemName: "bubble.left.and.bubble.right")
                .font(.largeTitle)
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
            Text("Ask beside the conversation").font(.headline)
            Group {
                if agent == .codex {
                    Text("Codex answers from the conversation so far, also while it works. It can read files, but changes nothing.")
                } else {
                    Text("Claude answers from the conversation so far, also while it works. It uses no tools.")
                }
            }
            .font(.subheadline)
            .foregroundStyle(.secondary)
        }
        .multilineTextAlignment(.center)
        .frame(maxWidth: .infinity)
        .padding(.top, 24)
        .padding(.horizontal)
    }
}

/// A question, and its answer or how it stands.
private struct SideExchangeRow: View {
    let exchange: SideChat.Exchange
    /// Another question can be asked now.
    let canAsk: Bool
    let again: () -> Void
    let quote: (String) -> Void
    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Spacer(minLength: 40)
                SelectableText(content: .plain(exchange.question))
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(10)
                    .background(.tint.opacity(colorScheme == .dark ? 0.32 : 0.15), in: RoundedRectangle(cornerRadius: 14))
            }
            switch exchange.state {
            case .sending, .asking(nil):
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text("Thinking…").foregroundStyle(.secondary)
                }
                .font(.subheadline)
                .accessibilityElement(children: .combine)
            case .asking(let text?):
                MarkdownView(text)
                ProgressView().controlSize(.small).accessibilityLabel("Writing the answer")
            case .answered(let answer):
                MarkdownView(answer)
                HStack(spacing: 4) {
                    Button { UIPasteboard.general.string = answer } label: {
                        Image(systemName: "doc.on.doc").iconButtonSize()
                    }
                    .accessibilityLabel("Copy")
                    Button { quote(answer) } label: {
                        Label("Quote in Conversation", systemImage: "text.quote").frame(minHeight: 44)
                    }
                }
                .font(.footnote)
                .foregroundStyle(.secondary)
                .buttonStyle(.borderless)
                .padding(.vertical, -8)
                .padding(.leading, -12)
            case .failed(let why):
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Image(systemName: "exclamationmark.circle.fill").foregroundStyle(Color.badText)
                        .accessibilityHidden(true)
                    Text("Not answered: \(why.text)").foregroundStyle(.secondary)
                }
                .font(.subheadline)
                .accessibilityElement(children: .combine)
                askAgain
            case .stopped:
                Text("Stopped").font(.subheadline).foregroundStyle(.secondary)
                askAgain
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var askAgain: some View {
        Button("Ask Again", action: again)
            .font(.subheadline.weight(.semibold))
            .buttonStyle(.borderless)
            .frame(minHeight: 44)
            .padding(.vertical, -10)
            .disabled(!canAsk)
    }
}

/// The side chat's composer: a field, the mic and Send, as the session's; Stop while an answer
/// is on its way.
private struct SideComposer: View {
    let session: SessionModel
    let online: Bool
    let ended: Bool
    let voice: VoiceInput
    var focused: FocusState<Bool>.Binding
    let ask: (String) -> Void
    let stop: () -> Void
    @Environment(\.displayScale) private var scale
    @Environment(\.colorScheme) private var colorScheme

    private var side: SideChat { session.side }
    private var text: String { side.draft.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var canAsk: Bool { online && side.asking == nil && !text.isEmpty && text.count <= Self.longest }
    /// As the Mac takes them.
    private static let longest = 8000

    /// As the session's composer: until the field is tapped, with nothing in it or to say.
    private var oneLine: Bool {
        !focused.wrappedValue && !voice.active && voice.error == nil && side.draft.isEmpty
    }

    private var placeholder: LocalizedStringKey {
        ended ? "Ended" : online ? "Ask a side question" : "Not Connected"
    }

    var body: some View {
        @Bindable var side = session.side
        VStack(alignment: .leading, spacing: 4) {
            VoiceDraftView(voice: voice, errorOnly: true)
            if text.count > Self.longest {
                Text("Too long to send.").font(.caption).foregroundStyle(Color.badText).padding(.horizontal, 4)
            }
            if voice.active {
                LiveDictation(voice: voice, written: side.draft)
                    .padding(.horizontal, 4)
                    .padding(.vertical, 6)
            }
            ComposerRows(oneLine: oneLine) {
                // Kept while dictating, without room, so that the keyboard stays as it was.
                TextField(placeholder, text: $side.draft, axis: .vertical)
                    .lineLimit(1...(oneLine ? 1 : 6))
                    .focused(focused)
                    .padding(.horizontal, 4)
                    .padding(.vertical, voice.active ? 0 : 6)
                    .frame(height: voice.active ? 0 : nil)
                    .opacity(voice.active ? 0 : 1)
                    .accessibilityHidden(voice.active)
                    .composerPart(.field)
                if voice.active {
                    Button { voice.cancel() } label: { RoundAction(symbol: "xmark", active: false, second: true) }
                        .accessibilityLabel("Discard dictation")
                        .composerPart(.lead)
                    DictationWave(voice: voice).padding(.horizontal, 6)
                        .composerPart(.middle)
                }
                MicButton(voice: voice, said: { side.draft = side.draft.appending(dictation: $0) }, stops: true)
                    .composerPart(.mic)
                Group {
                    if voice.active {
                        let ready = online && side.asking == nil && voice.state == .listening
                        Button(action: askDictation) { RoundAction(symbol: "arrow.up", active: ready) }
                            .disabled(!ready)
                            .accessibilityLabel("Stop dictation and send")
                    } else if side.asking != nil {
                        Button(action: stop) { RoundAction(symbol: "stop.fill", active: online) }
                            .disabled(!online)
                            .accessibilityLabel("Stop")
                    } else if !oneLine {
                        Button { if canAsk { ask(text) } } label: { RoundAction(symbol: "arrow.up", active: canAsk) }
                            .disabled(!canAsk)
                            .accessibilityLabel("Send")
                    }
                }
                .composerPart(.action)
            }
        }
        .padding(.leading, oneLine ? 12 : 8)
        .padding(.trailing, 8)
        .padding(.top, oneLine ? 2 : 6)
        .padding(.bottom, 2)
        .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: oneLine ? 24 : 22))
        .overlay {
            if colorScheme == .light {
                RoundedRectangle(cornerRadius: oneLine ? 24 : 22).strokeBorder(Color.primary.opacity(0.08), lineWidth: 1 / scale)
            }
        }
        .contentShape(RoundedRectangle(cornerRadius: oneLine ? 24 : 22))
        .onTapGesture { focused.wrappedValue = true }
        .animation(.easeOut(duration: 0.15), value: oneLine)
        .padding(.horizontal, TextStyles.side)
        .padding(.top, 6)
        .padding(.bottom, 4)
        .onChange(of: voice.leftover) { _, _ in
            // Cut short: what was heard, to review.
            if let heard = voice.takeLeftover() { side.draft = side.draft.appending(dictation: heard) }
        }
    }

    /// Send while dictating: stops, and asks what was said with what was written, unless it is
    /// discarded meanwhile.
    private func askDictation() {
        Task {
            guard await voice.stopToSend({ side.draft = side.draft.appending(dictation: $0) }) else { return }
            if canAsk { ask(text) }
        }
    }
}

/// Above the session's composer: the side chat answered while its sheet was closed.
struct SideAnswerButton: View {
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Label("Answered in Side Chat", systemImage: "bubble.left.and.bubble.right.fill")
                .font(.footnote.weight(.semibold))
                .padding(.horizontal, 14)
                .frame(minHeight: 36)
                .background(.regularMaterial, in: Capsule())
        }
        .buttonStyle(.plain)
        .foregroundStyle(.tint)
        .frame(minHeight: 44)
        .padding(.top, 4)
    }
}
