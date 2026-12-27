import DenreiKit
import SwiftUI

/// One session: the timeline, the open approval and the composer.
struct SessionView: View {
    let host: HostConnection
    let session: SessionModel
    @State private var error: String?
    @Environment(AppLock.self) private var lock
    @State private var openOnMac = false
    /// Stop of a turn started at the Mac, to confirm.
    @State private var stoppingAtMac: Command.Op?
    /// End, while it is confirmed.
    @State private var ending: EndRequest?
    @State private var showingSettings = false
    /// The composer's mode button's sheet.
    @State private var showingModes = false
    @State private var showingTasks = false
    @State private var showingSide = false
    @State private var resuming = false
    /// `/compact` chosen, with its instructions, until it is confirmed.
    @State private var compacting: String?
    /// `/clear` (or Codex's `/new`) chosen, until it is confirmed.
    @State private var renewing: SlashCommand?
    /// The End that goes before the new session, as its confirmation came up.
    @State private var renewingEnd: Command.Op?
    /// `/plan` chosen, until it is confirmed.
    @State private var planning = false
    /// `/rename` chosen without a name: the name being written.
    @State private var renaming: String?
    /// `/export`'s file, while the share sheet shows it.
    @State private var exported: ExportedFile?
    /// A short confirmation at the top (`/copy`), gone after a moment.
    @State private var toast: String?
    /// Which of the timeline's entries there are.
    @State private var laidOut = LaidOutEnd()
    /// The folded turns opened.
    @State private var openFolds: Set<String> = []
    /// The tool calls whose details show.
    @State private var openTools = OpenTools()
    @State private var voice = VoiceInput()
    @State private var reader = ReplyReader()
    @State private var handsFree = 0
    @Environment(\.scenePhase) private var scenePhase
    @Environment(AppModel.self) private var model
    /// How tall the session is, and its composer: the approval card scrolls within what is
    /// left.
    @State private var height: CGFloat = 0
    @State private var composerHeight: CGFloat = 0

    private var timeline: some View {
        let entries = TimelineEntry.layout(session.items, running: session.turnRuns, open: openTools.rows.union(openFolds))
        // Only the latest instruction says it was delivered; the others say so only when
        // something went otherwise.
        let latest = session.pending.isEmpty
            ? session.items.last { if case .user(_, .device, _) = $0.kind { true } else { false } }?.id : nil
        let start = laidOut.start(of: entries.map(\.first)) { id in entries.lastIndex { $0.holds(id) } }
        return ScrollViewReader { proxy in
            ScrollView {
                VStack(alignment: .leading, spacing: TextStyles.blockSpacing) {
                    ForEach(entries[start...]) { entry in
                        entryView(entry, latest: latest).id(entry.id)
                    }
                    if entries.isEmpty, session.pending.isEmpty {
                        Text("Instructions and replies show here.")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                            .frame(maxWidth: .infinity)
                            .padding(.top, 40)
                    }
                    // This device's instructions on their way.
                    ForEach(session.pending) { prompt in
                        UserBubble(text: prompt.text, origin: .device, delivery: prompt.delivery, images: prompt.images,
                                   command: prompt.command, agent: session.summary.agent,
                                   canCancel: host.state == .online && !session.cancelling.contains(prompt.commandID),
                                   cancel: session.cancelsPrompts && prompt.isQueued ? { cancel(prompt) } : nil)
                            .id(prompt.id)
                    }
                    Color.clear.frame(height: 0).id(Self.end)
                }
                .padding(.horizontal, TextStyles.side)
                .padding(.vertical)
                .background(ScrollViewFinder(laidOut: laidOut))
            }
            .defaultScrollAnchor(.bottom)
            .modifier(LaysOutEarlier(laidOut: laidOut))
            // The keyboard goes with a drag down the timeline, or a tap on it.
            .scrollDismissesKeyboard(.interactively)
            .simultaneousGesture(SpatialTapGesture(coordinateSpace: .global).onEnded { tap in
                guard !SelectableTextView.selects(at: tap.location) else { return }
                UIApplication.shared.sendAction(#selector(UIResponder.resignFirstResponder), to: nil, from: nil, for: nil)
            })
            .modifier(FollowsEnd(shown: TimelineEnd(last: session.items.last?.id, pending: session.pending.map(\.id),
                                                    activity: session.activity != nil),
                                 end: Self.end, proxy: proxy, button: true) { before, now in
                // Sent here.
                now.pending.contains { !before.pending.contains($0) }
            })
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            VStack(spacing: 0) {
                if let approval = session.approval {
                    ApprovalCard(approval: approval, agent: session.summary.agent,
                                 projectDir: session.summary.cwd,
                                 // Connected, and caught up since: a decision can reach the Mac.
                                 actionable: host.state == .online && session.approvalActionable,
                                 available: height > 0 ? height - composerHeight - 24 : .infinity,
                                 atMac: session.summary.turnAtMac) { decision, reason in
                        await decide(approval, decision, reason)
                    }
                    .id(approval.n)
                    .padding(.horizontal, TextStyles.side)
                    .padding(.top, 8)
                }
                if session.side.unread {
                    SideAnswerButton {
                        session.side.openUnread()
                        showingSide = true
                    }
                }
                StatusLine(host: host, session: session, closed: model.closed.contains(host.id)) {
                    showingTasks = true
                }
                if session.openAtMac, session.summary.rc {
                    AtMacBanner(host: host, session: session)
                }
                if let mac = session.elsewhere {
                    ElsewhereBanner(host: host, session: session, mac: mac, dictating: voice.active)
                } else if session.archived {
                    ArchivedBanner(host: host, session: session)
                }
                if session.resumable(in: host) {
                    // Ended: in place of the composer, what goes on with its conversation.
                    ProminentButton("Resume") { resuming = true }
                        .disabled(host.state != .online)
                        .padding(.horizontal, TextStyles.side)
                        .padding(.vertical, 8)
                        .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { composerHeight = $0 }
                } else {
                    Composer(session: session, host: host,
                             online: host.state == .online && session.summary.rc, voice: voice,
                             handsFree: handsFree, openSettings: { showingSettings = true },
                             openModes: { showingModes = true },
                             stop: stop, perform: perform)
                        // Another session shown in this one's place has a composer of its own.
                        .id(ObjectIdentifier(session))
                        .modifier(StopAtMacDialog(asked: $stoppingAtMac) { run($0) })
                        // What is written stays as it was sent with the copy, until that is there.
                        .disabled(session.startingCopy)
                        .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { composerHeight = $0 }
                }
            }
            .background(alignment: .top) { ComposerBackdrop() }
        }
        .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { height = $0 }
    }

    @ViewBuilder
    private func entryView(_ entry: TimelineEntry, latest: String?) -> some View {
        let cwd = session.summary.cwd
        switch entry {
        case .item(let item):
            if case let .user(text, origin, attachments) = item.kind {
                let failure = item.commandID.flatMap { session.failures[$0] }
                UserBubble(text: text, origin: origin, delivery: session.delivery(of: item), attachments: attachments,
                           command: item.command, agent: session.summary.agent,
                           latest: item.id == latest, failure: failure,
                           canResend: host.state == .online && session.summary.rc && session.draft.isEmpty
                               && session.images.isEmpty) {
                    session.requestResend(item)
                }
            } else {
                TimelineRow(item: item)
            }
        case let .notice(item, times):
            if let detail = session.noticeDetails[item.id], let card = NoticeCard(detail: detail, item: item) {
                card
            } else {
                NoticeRow(item: item, times: times)
            }
        case .tools(let items):
            ToolGroup(items: items, cwd: cwd)
        case .folded(let fold):
            FoldedTools(fold: fold, cwd: cwd, open: Binding(
                get: { openFolds.contains(fold.id) },
                set: {
                    if $0 {
                        openFolds.insert(fold.id)
                    } else {
                        openFolds.remove(fold.id)
                        // Closed with it: open, they would keep it from folding.
                        openTools.rows.subtract(fold.items.map(\.id))
                    }
                }))
        }
    }

    var body: some View {
        timeline
        .environment(host)
        .opensTools(openTools)
        .navigationTitle(session.title)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .principal) {
                SessionHeader(host: host, session: session)
            }
            if session.side.offered, session.summary.section != .ended {
                ToolbarItem(placement: .secondaryAction) {
                    Button("Side Chat", systemImage: "bubble.left.and.bubble.right") { showingSide = true }
                }
            }
            ToolbarItem(placement: .secondaryAction) {
                let running = BackgroundTasks.named(in: session.summary).count { $0.state == .running }
                Button(running > 0 ? "Background Tasks (\(running))" : "Background Tasks", systemImage: "square.stack.3d.up") {
                    showingTasks = true
                }
            }
            if session.commandAtMac(in: host) != nil {
                ToolbarItem(placement: .secondaryAction) {
                    Button("Open on Mac", systemImage: "desktopcomputer") { openOnMac = true }
                }
            }
            ToolbarItem(placement: .secondaryAction) {
                Button("Rename", systemImage: "pencil") { renaming = session.title }
                    .disabled(host.state != .online)
            }
            ToolbarItem(placement: .secondaryAction) {
                Button("Copy Path", systemImage: "doc.on.doc") { UIPasteboard.general.string = session.summary.cwd }
            }
            if session.endable(in: host) {
                ToolbarItem(placement: .secondaryAction) {
                    Button("End Session", systemImage: "xmark.circle", role: .destructive) { end() }
                        .disabled(host.state != .online)
                }
            }
            if session.resumable(in: host) {
                ToolbarItem(placement: .secondaryAction) {
                    Button("Resume", systemImage: "arrow.clockwise") { resuming = true }
                        .disabled(host.state != .online)
                }
            }
        }
        .sheet(isPresented: $openOnMac) {
            OpenOnMacSheet(host: host, session: session)
        }
        .sheet(isPresented: $showingSettings) {
            LaunchSettingsSheet(host: host, session: session)
        }
        .sheet(isPresented: $showingModes) {
            ModeSheet(host: host, session: session, apply: apply(mode:))
        }
        .sheet(isPresented: $showingTasks) {
            BackgroundTasksSheet(host: host, session: session)
        }
        .sheet(isPresented: $showingSide) {
            SideChatSheet(host: host, session: session, vocabulary: voice.vocabulary)
        }
        .onChange(of: showingSide) { _, showing in
            // The sheet has a mic of its own.
            if showing { quiet() }
        }
        .sheet(isPresented: $resuming) {
            ResumeSheet(host: host, session: session)
        }
        .task(id: ResumeAsked(online: host.state == .online, resumable: session.summary.section == .ended)) {
            // Whether the Mac resumes this agent's conversations, once it could be resumed.
            let agent = session.summary.agent
            guard host.state == .online, session.conversationID != nil, host.asksAgain(agent),
                  session.summary.section == .ended else { return }
            await host.loadModels(agent)
        }
        .onChange(of: session.copiedTo) { _, id in
            // The copy takes this session's place on the screen.
            guard let id else { return }
            session.copiedTo = nil
            host.openLaunch = id
        }
        .alert("Couldn't make a copy", isPresented: Binding(get: { session.copyError != nil },
                                                            set: { if !$0 { session.copyError = nil } })) {
            Button("OK") {}
        } message: {
            Text(session.copyError ?? "")
        }
        .onChange(of: lock.locked) { _, locked in
            // Nothing stays above the lock screen.
            if locked {
                showingSettings = false
                showingModes = false
                showingTasks = false
                showingSide = false
                resuming = false
                openOnMac = false
                stoppingAtMac = nil
                ending = nil
                quiet()
            }
        }
        .onChange(of: scenePhase) { _, phase in
            if phase == .background { quiet() }
        }
        .onDisappear { quiet() }
        .onChange(of: voice.active) { _, listening in
            // Listening takes the audio: reading stops.
            if listening { reader.stop() }
        }
        .task(id: host.state == .online) {
            // Words of the session's project, for dictation (once per opening).
            guard host.state == .online, voice.vocabulary.isEmpty else { return }
            if let vocabulary = try? await host.vocabulary(.session(session.id)) { voice.vocabulary = vocabulary.terms }
        }
        .onChange(of: live) { _, live in
            // Ended: nothing more is read or heard.
            if !live { quiet() }
        }
        .onChange(of: session.latestReply) { _, reply in
            guard let reply, live, Settings.shared.readRepliesAloud, scenePhase == .active, !lock.locked, !voice.active
            else { return }
            reader.finished = {
                // Hands-free: with headphones, listen again for the next instruction.
                guard live, Settings.shared.handsFree, AudioRoute.headphones, scenePhase == .active, !lock.locked
                else { return }
                handsFree += 1
            }
            reader.read(reply.markdown)
        }
        .modifier(commandDialogs)
        .confirmationDialog("End this session?",
                            isPresented: Binding(get: { ending != nil }, set: { if !$0 { ending = nil } }),
                            titleVisibility: .visible, presenting: ending) { end in
            Button("End", role: .destructive) { run(end.command, quiet: true) }
        } message: { _ in
            Text(session.endMessage(in: host))
        }
        .alert("Couldn't do that", isPresented: Binding(get: { error != nil }, set: { if !$0 { error = nil } })) {
            Button("OK") {}
        } message: {
            Text(error ?? "")
        }
    }

    private var commandDialogs: CommandDialogs {
        CommandDialogs(agent: session.summary.agent, inPlace: session.takesSettingsAnytime, atMac: session.openAtMac,
                       worktree: session.fresh(in: host).worktree, ends: session.endMessage(in: host),
                       compacting: $compacting, renewing: $renewing, planning: $planning, renaming: $renaming,
                       exported: $exported, toast: $toast, compact: { run(command: "compact", $0) },
                       renew: renew, plan: plan, rename: rename)
    }

    /// What slash commands show: the confirmations of `/compact`, `/clear` and `/plan`, the
    /// name `/rename` asks for, `/export`'s share sheet and `/copy`'s confirmation. Apart so
    /// the body type-checks in time.
    private struct CommandDialogs: ViewModifier {
        let agent: Agent
        /// Claude Code takes settings and compacts in place (the Mac's denrei runs it).
        let inPlace: Bool
        /// The Mac has the conversation: what is changed here waits for it.
        let atMac: Bool
        /// The new session of `/clear` starts in a new worktree.
        let worktree: Bool
        /// What becomes of the session and its conversation once it is ended.
        let ends: String
        @Binding var compacting: String?
        @Binding var renewing: SlashCommand?
        @Binding var planning: Bool
        @Binding var renaming: String?
        @Binding var exported: ExportedFile?
        @Binding var toast: String?
        let compact: (String) -> Void
        let renew: () -> Void
        let plan: () -> Void
        let rename: (String) -> Void

        func body(content: Content) -> some View {
            content
                .confirmationDialog("Compact the conversation?",
                                    isPresented: Binding(get: { compacting != nil }, set: { if !$0 { compacting = nil } }),
                                    titleVisibility: .visible, presenting: compacting) { args in
                    Button("Compact") { compact(args) }
                } message: { _ in
                    if agent == .codex {
                        Text("Codex goes on with a summary of the conversation so far in place of it.")
                    } else if inPlace {
                        Text("Claude Code goes on with a summary of the conversation so far in place of it.")
                    } else {
                        Text("Claude Code restarts with a summary of the conversation so far in place of it.")
                    }
                }
                .confirmationDialog("End this session and start a new one here?",
                                    isPresented: Binding(get: { renewing != nil }, set: { if !$0 { renewing = nil } }),
                                    titleVisibility: .visible, presenting: renewing) { _ in
                    Button("End and Start New", role: .destructive, action: renew)
                } message: { _ in
                    Text(ends + "\n" + (worktree
                        ? String(localized: "A new session starts in a new worktree of the same repository, with the same settings. Changes that aren't committed stay in the old one.")
                        : String(localized: "A new session starts in the same directory with the same settings.")))
                }
                .confirmationDialog("Switch to Plan mode?", isPresented: $planning, titleVisibility: .visible) {
                    Button("Switch to Plan Mode", action: plan)
                } message: {
                    if agent == .codex {
                        Text("Codex is in Plan mode from its next turn, with the same model and effort. It proposes a plan before it changes anything.")
                    } else if atMac {
                        Text("Claude Code is in Plan mode once the conversation goes on here, with the same model and effort. It plans, and asks before it changes anything.")
                    } else if inPlace {
                        Text("Claude Code switches to Plan mode at once, with the same model and effort. It plans, and asks before it changes anything.")
                    } else {
                        Text("Claude Code restarts in Plan mode, with the same model and effort. It plans, and asks before it changes anything.")
                    }
                }
                .alert("Rename", isPresented: Binding(get: { renaming != nil }, set: { if !$0 { renaming = nil } })) {
                    TextField("Label", text: Binding(get: { renaming ?? "" }, set: { renaming = $0 }))
                    Button("Cancel", role: .cancel) {}
                    Button("Rename") { if let name = renaming { rename(name) } }
                }
                .sheet(item: $exported) { file in
                    ShareSheet(items: [file.url]).ignoresSafeArea()
                }
                .overlay(alignment: .top) {
                    if let toast {
                        Text(toast)
                            .font(.footnote.weight(.medium))
                            .padding(.horizontal, 14)
                            .padding(.vertical, 8)
                            .background(.regularMaterial, in: Capsule())
                            .padding(.top, 8)
                            .transition(.move(edge: .top).combined(with: .opacity))
                            .task {
                                try? await Task.sleep(for: .seconds(2))
                                withAnimation { self.toast = nil }
                            }
                            .onAppear { AccessibilityNotification.Announcement(toast).post() }
                    }
                }
                .animation(.easeOut(duration: 0.2), value: toast)
        }
    }

    /// A slash command the app runs: one of its own (`/copy`, `/export`, `/rename`, `/btw`,
    /// which opens the side chat), Settings
    /// for `/model` and `/effort`, `/plan` once confirmed, the daemon's built-ins (`/compact`
    /// once confirmed, `/btw` with its question), and a new session in place of this one
    /// (`/clear`, `/new`).
    private func perform(_ command: SlashCommand, _ args: String) {
        if SlashPalette.isLocal(command) { return local(command.name, args) }
        switch command.run {
        case .settings where command.name == "plan":
            session.draft = ""
            if session.summary.launchSettings.mode == "plan" {
                toast = String(localized: "This session is already in Plan mode.")
            } else if let blocked = session.settingsBlocked(in: host) {
                error = blocked
            } else {
                planning = true
            }
        case .settings:
            session.draft = ""
            showingSettings = true
        case .daemon where command.name == "compact":
            compacting = args
        case .daemon where command.name == "btw" && args.isEmpty:
            // A Mac without side chats: it needs the question.
            session.draft = "/btw "
        case .daemon:
            run(command: command.name, args)
        case .newSession:
            renewingEnd = host.endCommand(session: session.id)
            // A new worktree doesn't have what wasn't committed in this one.
            if session.endAsks(in: host) || session.fresh(in: host).worktree { renewing = command } else { renew() }
        default:
            break
        }
    }

    /// The commands the app runs itself: nothing is sent but a rename and a side question.
    private func local(_ name: String, _ args: String) {
        session.draft = ""
        switch name {
        case "copy":
            if let reply = session.lastReply {
                UIPasteboard.general.string = reply
                toast = String(localized: "Copied the last reply")
            } else {
                toast = String(localized: "There is no reply to copy yet.")
            }
        case "export":
            do {
                exported = try SessionExport.write(session)
            } catch {
                self.error = String(localized: "The conversation couldn't be exported: \(error.localizedDescription)")
            }
        case "btw":
            showingSide = true
            // One at a time: while an answer is on its way, the question waits in the sheet.
            if !args.isEmpty { host.askOrKeep(args, beside: session) }
        case "rename":
            if args.isEmpty { renaming = session.title } else { rename(args) }
        default:
            break
        }
    }

    private func rename(_ name: String) {
        run(.sessionRename(session: session.id, label: name.trimmingCharacters(in: .whitespacesAndNewlines)))
    }

    /// `/plan`: the settings it runs with, in Plan mode, as Model and Effort would apply them.
    private func plan() {
        Task {
            do {
                try await apply(mode: "plan")
            } catch {
                self.error = LaunchRefusal.text(error, for: .settings)
            }
        }
    }

    /// Changes the session's permission mode, with its model and effort as they are, as
    /// Model and Effort's Apply would; what the Mac says happens next is a notice.
    private func apply(mode: String?) async throws {
        let current = session.summary.launchSettings
        let settings = LaunchSettings(model: current.model, effort: current.effort, mode: mode)
        let message = try await host.change(settings: settings, keep: [.model, .effort], of: session.id)
        session.settingsAnswered(message)
    }

    /// Stops the turn that runs: at once, or after a confirmation when it was started at the Mac.
    private func stop() {
        if session.stopsAtMac { stoppingAtMac = session.stop } else { run(session.stop) }
    }

    /// Ends this session: at once, or after a confirmation when something is lost by it.
    private func end() {
        let request = host.endRequest(session)
        if session.endAsks(in: host) { ending = request } else { run(request.command, quiet: true) }
    }

    /// Launches a new session in this one's directory with its settings, and ends this one once
    /// that has started, so one that can't be launched costs nothing; the new launch's screen
    /// shows how it starts.
    private func renew() {
        let s = session.summary
        let place = session.fresh(in: host)
        let request = LaunchRequest(
            agent: s.agent,
            candidate: LaunchCandidate(name: URL(fileURLWithPath: place.path).lastPathComponent, path: place.path,
                                       lastUsed: 0, git: place.worktree),
            worktree: place.worktree, prompt: "", settings: s.launchSettings)
        let end = renewingEnd ?? host.endCommand(session: session.id)
        session.draft = ""
        Task {
            var ended = false
            do {
                let id: String
                do {
                    id = try await host.launch(request)
                } catch let failed as HostConnection.CommandFailed where failed.code == "limit" {
                    // The list is full: this one makes room.
                    try await host.send(end)
                    ended = true
                    id = try await host.launch(request)
                }
                host.openLaunch = id
                guard !ended, let started = await host.started(launch: id) else {
                    if !ended { session.localNotice(String(localized: "This session is still open: the new one hadn't started after two minutes.")) }
                    return
                }
                guard started else { return }
                do {
                    try await host.send(end)
                } catch {
                    // This session's screen is gone: it says so when it is opened.
                    session.localNotice(LaunchRefusal.text(error, for: .end), level: .warn)
                }
            } catch {
                self.error = LaunchRefusal.text(error, for: .start)
            }
        }
    }

    private struct ResumeAsked: Equatable {
        var online: Bool
        var resumable: Bool
    }

    /// Not ended: replies are read and instructions heard.
    private var live: Bool { session.summary.section != .ended }

    /// Nothing is read or heard once the session isn't shown.
    private func quiet() {
        reader.stop()
        // What was heard so far stays, in the composer, to look at.
        let heard = voice.draft.trimmingCharacters(in: .whitespacesAndNewlines)
        if voice.active, !heard.isEmpty { session.draft = session.draft.appending(dictation: heard) }
        voice.cancel()
    }

    /// Takes an instruction that waits out of the Mac's queue. Handed to the agent just before, it
    /// stands, which its row shows.
    private func cancel(_ prompt: PendingPrompt) {
        session.cancelBegan(prompt.commandID)
        Task {
            defer { session.cancelAnswered(prompt.commandID) }
            do {
                try await host.send(.promptCancel(session: session.id, prompt: prompt.commandID))
            } catch let failed as HostConnection.CommandFailed where failed.code == "not_found" {
            } catch {
                self.error = error.userText
            }
        }
    }

    private func decide(_ approval: Event.ApprovalRequest, _ decision: Decision, _ reason: String?) async -> Bool {
        guard !lock.locked, await AppLock.confirmApproval(), !lock.locked else { return false }
        // Authentication takes a while: the connection may have dropped and come back, with
        // the replay still under way, or the request been answered meanwhile. Then nothing is
        // sent, and the card shows what is current.
        guard host.state == .online, session.canAnswer(approval) else { return false }
        do {
            // Bound to what the card showed: a request that changed since is refused.
            let result = try await host.send(
                .approvalDecide(
                    session: session.id, n: approval.n, decision: decision, reason: reason, digest: approval.digest))
            // For example: allowed once, because no session-wide rule could be made.
            if let message = result.message { session.localNotice(message.userText) }
        } catch let failed as HostConnection.CommandFailed where failed.code == "changed" {
            // Usually the Mac hands the request back at once (a file to edit no longer as
            // shown): it is answered there. Otherwise the card shows the request as it is now.
            // Nothing is sent again either way.
            for _ in 0..<20 where session.resolutions[approval.n] == nil {
                try? await Task.sleep(for: .milliseconds(150))
            }
            if let decision = session.resolutions[approval.n] {
                self.error = decision == .handedBack
                    ? String(localized: "This request is no longer open: the turn it was for is over.")
                    : String(localized: "This request changed, and is no longer waiting: \(SessionModel.describe(decision)).")
            } else if session.approval?.n == approval.n {
                self.error = String(localized: "This request changed; look at it again.")
            } else {
                self.error = String(localized: "This request changed, and is no longer waiting here.")
            }
        } catch {
            self.error = error.userText
        }
        // Also when it failed: the alert that says why shows over the session.
        return true
    }

    /// `quiet`: what the Mac answers isn't shown.
    private func run(_ op: Command.Op, quiet: Bool = false) {
        Task {
            do {
                // A stop with nothing to stop, or one already under way, says so.
                let result = try await host.send(op)
                if !quiet, let message = result.message { session.localNotice(message.userText) }
            } catch {
                self.error = LaunchRefusal.Kind(op).map { LaunchRefusal.text(error, for: $0) } ?? error.userText
            }
        }
    }

    /// Has the Mac run built-in `name`, which what is written in the composer asks for. That
    /// goes, and comes back if the command fails.
    private func run(command name: String, _ args: String) {
        let id = session.sending(command: name, args: args)
        // What it says comes as its own row; until then, a line says it runs. A compaction shows as
        // the session's own state.
        if name != "compact" { session.runningNotice(name, id) }
        Task {
            do {
                // What comes of it is a row of its own.
                try await host.send(
                    .sessionCommand(session: session.id, name: name, args: args.isEmpty ? nil : args), commandID: id)
                session.commandTaken(id)
            } catch {
                session.commandFailed(id, refused: error is HostConnection.CommandFailed)
                self.error = error.userText
            }
        }
    }
}

/// Asks before Stop ends a turn started in a terminal at the Mac.
private struct StopAtMacDialog: ViewModifier {
    @Binding var asked: Command.Op?
    let stop: (Command.Op) -> Void

    func body(content: Content) -> some View {
        content.confirmationDialog(
            "Stop what runs at the Mac?", isPresented: Binding(get: { asked != nil }, set: { if !$0 { asked = nil } }),
            titleVisibility: .visible, presenting: asked
        ) { op in
            Button("Stop", role: .destructive) { stop(op) }
        } message: { _ in
            Text("This turn was started in a terminal at the Mac.")
        }
    }
}

/// What the end of the timeline shows, to keep it in view as it changes.
private struct TimelineEnd: Equatable {
    var last: String?
    var pending: [String]
    var activity: Bool
}

extension SessionView {
    fileprivate static let end = "end"
}

/// A reply, or a row the layout doesn't group.
struct TimelineRow: View {
    let item: TimelineItem

    var body: some View {
        switch item.kind {
        case let .user(text, origin, attachments):
            UserBubble(text: text, origin: origin, delivery: nil, attachments: attachments)
        case let .assistant(markdown, _):
            if let files = item.files {
                VStack(alignment: .leading, spacing: 12) {
                    MarkdownView(markdown)
                    FileCards(reply: files)
                }
            } else {
                MarkdownView(markdown)
            }
        case .tool:
            // Laid out in a group.
            EmptyView()
        case .notice:
            NoticeRow(item: item, times: 1)
        case let .output(name, markdown, title, format):
            if format == "diff" {
                CommandDiffCard(name: name, diff: markdown)
            } else {
                CommandOutputCard(name: name, markdown: markdown, title: title, plain: format != nil)
            }
        }
    }
}

/// A notice: a small grey line, centred. Colour only on the mark of a warning or an error.
private struct NoticeRow: View {
    let item: TimelineItem
    /// How many times it was said in a row.
    let times: Int

    var body: some View {
        if case let .notice(text, level) = item.kind {
            let shown = times > 1 ? String(localized: "\(text) (\(times) times)") : text
            HStack(alignment: .firstTextBaseline, spacing: 4) {
                switch level {
                case .error:
                    Image(systemName: "xmark.octagon.fill").foregroundStyle(Color.badText)
                        .accessibilityLabel("Error")
                case .warn:
                    Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(Color.warningText)
                        .accessibilityLabel("Warning")
                default:
                    EmptyView()
                }
                Text(shown).foregroundStyle(.secondary).multilineTextAlignment(.center)
            }
            .font(.caption)
            .frame(maxWidth: .infinity)
            .accessibilityElement(children: .combine)
        }
    }
}

/// A notice the user can act on: what happened in a few words, what to do, the command to
/// copy, and the Mac's words under Details.
/// What a command the daemon ran said (`/context`, `/usage`): its name, and its Markdown,
/// cut to a few lines until opened.
private struct CommandOutputCard: View {
    let name: String
    let markdown: String
    /// The question it answers (`/btw`), as its title.
    var title: String? = nil
    /// Plain text, in a format this version doesn't know: shown as it is.
    var plain = false
    @State private var open = false
    @State private var height: CGFloat = 0
    @Environment(\.displayScale) private var scale
    private static let shut: CGFloat = 220

    var body: some View {
        let long = height > Self.shut + 40
        VStack(alignment: .leading, spacing: 8) {
            if let title {
                Label {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(verbatim: "/" + name).font(.caption.monospaced()).foregroundStyle(.secondary)
                        Text(title).font(.subheadline.weight(.semibold))
                    }
                } icon: {
                    Image(systemName: "questionmark.bubble").foregroundStyle(.secondary)
                }
                .accessibilityElement(children: .combine)
            } else {
                Label {
                    Text(verbatim: "/" + name).font(.subheadline.monospaced().weight(.semibold))
                } icon: {
                    Image(systemName: "terminal").foregroundStyle(.secondary)
                }
            }
            Group {
                if plain {
                    Text(verbatim: markdown).font(.footnote.monospaced()).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                } else {
                    MarkdownView(markdown)
                }
            }
                .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { height = $0 }
                .frame(maxHeight: long && !open ? Self.shut : nil, alignment: .top)
                .clipped()
                .mask {
                    if long, !open {
                        LinearGradient(stops: [.init(color: .black, location: 0.75), .init(color: .clear, location: 1)],
                                       startPoint: .top, endPoint: .bottom)
                    } else {
                        Color.black
                    }
                }
            if long {
                Button(open ? "Show less" : "Show all") { withAnimation { open.toggle() } }
                    .font(.footnote)
                    .buttonStyle(.borderless)
                    .frame(minHeight: 44)
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(Color(.separator), lineWidth: 1 / scale))
    }
}

/// What `/diff` said, when it is a unified diff: each file with its counts, and its diff
/// (long ones shortened, with Show all, and Full Screen). With more than three files, each
/// opens on a tap.
private struct CommandDiffCard: View {
    let name: String
    let diff: String
    @State private var open: Set<String> = []
    @State private var full: UnifiedDiff.File?
    @Environment(\.displayScale) private var scale

    var body: some View {
        let files = UnifiedDiff.files(diff)
        let all = UnifiedDiff.stats(UnifiedDiff.parse(diff))
        let folds = files.count > 3
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 6) {
                Label {
                    Text(verbatim: "/" + name).font(.subheadline.monospaced().weight(.semibold))
                } icon: {
                    Image(systemName: "terminal").foregroundStyle(.secondary)
                }
                Spacer(minLength: 8)
                Text("\(files.count) files").font(.caption).foregroundStyle(.secondary)
                DiffCounts(added: all.added, removed: all.removed)
            }
            ForEach(files) { file in
                let shown = !folds || open.contains(file.id)
                VStack(alignment: .leading, spacing: 6) {
                    Button {
                        withAnimation { if open.contains(file.id) { open.remove(file.id) } else { open.insert(file.id) } }
                    } label: {
                        HStack(spacing: 6) {
                            Text(verbatim: file.path).font(.footnote.monospaced()).lineLimit(1).truncationMode(.head)
                            Spacer(minLength: 8)
                            let counts = UnifiedDiff.stats(UnifiedDiff.parse(file.diff))
                            DiffCounts(added: counts.added, removed: counts.removed)
                            if folds {
                                Image(systemName: "chevron.right").font(.caption2.weight(.semibold))
                                    .foregroundStyle(.tertiary).rotationEffect(.degrees(shown ? 90 : 0))
                            }
                        }
                        .frame(minHeight: 32)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .disabled(!folds)
                    .accessibilityValue(folds ? Text(shown ? "Expanded" : "Collapsed") : Text(verbatim: ""))
                    if shown {
                        DiffView(file.diff)
                        Button("Full Screen", systemImage: "arrow.up.left.and.arrow.down.right") { full = file }
                            .font(.footnote)
                            .buttonStyle(.borderless)
                            .frame(minHeight: 44)
                    }
                }
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(Color(.separator), lineWidth: 1 / scale))
        .sheet(item: $full) { file in
            DiffSheet(title: file.path, diff: file.diff, detail: nil)
        }
    }
}

/// "+12 −3", in the diff's colors.
private struct DiffCounts: View {
    let added: Int
    let removed: Int

    var body: some View {
        HStack(spacing: 4) {
            Text(verbatim: "+\(added)").foregroundStyle(Color.goodText)
            Text(verbatim: "−\(removed)").foregroundStyle(Color.badText)
        }
        .font(.caption.monospacedDigit())
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(Text(verbatim: [String(localized: "\(added) lines added"),
                                            String(localized: "\(removed) lines removed")].joined(separator: ", ")))
    }
}

struct NoticeCard: View {
    /// The codes shown so: each has a short title and a next step.
    static let codes: Set<String> = ["claude_not_resumed", "claude_resume_stopped", "claude_settings_stopped"]

    let title: String
    let next: String
    let hint: String?
    let full: String
    @State private var details = false
    @State private var copied = false

    init?(detail: JSONValue, item: TimelineItem) {
        guard case .object(let d) = detail, case .string(let code)? = d["code"], case let .notice(text, _) = item.kind
        else { return nil }
        switch code {
        case "claude_not_resumed":
            title = String(localized: "Claude Code couldn't be resumed")
            next = String(localized: "The next instruction tries again. It can also be continued at the Mac.")
        case "claude_resume_stopped":
            title = String(localized: "Claude Code couldn't be resumed")
            next = String(localized: "The session was stopped. It can be continued at the Mac.")
        case "claude_settings_stopped":
            title = String(localized: "Claude Code couldn't restart with the new settings")
            next = String(localized: "The session was stopped. It can be continued at the Mac.")
        default:
            return nil
        }
        if case .string(let hint)? = d["hint"], !hint.isEmpty { self.hint = hint } else { hint = nil }
        full = text
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Label {
                Text(title).font(.subheadline.weight(.semibold))
            } icon: {
                Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(Color.warningText)
            }
            Text(next).font(.footnote).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            HStack(spacing: 8) {
                if let hint {
                    Button(copied ? "Copied" : "Copy Command", systemImage: copied ? "checkmark" : "doc.on.doc") {
                        UIPasteboard.general.string = hint
                        copied = true
                    }
                    .buttonStyle(.bordered)
                    .buttonBorderShape(.capsule)
                    .controlSize(.small)
                    .accessibilityValue(hint)
                }
                Button(details ? "Hide Details" : "Details") { withAnimation { details.toggle() } }
                    .buttonStyle(.borderless)
                    .controlSize(.small)
                    .frame(minWidth: 44, minHeight: 44)
                    .contentShape(Rectangle())
            }
            .font(.footnote)
            if details {
                Text(full).font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(.fill.quaternary, in: RoundedRectangle(cornerRadius: 12))
    }
}

/// An instruction: its text and images, where it came from and, for a device's, how far it
/// got.
private struct UserBubble: View {
    let text: String
    let origin: Origin
    let delivery: Delivery?
    var attachments: [Attachment] = []
    /// Images of an instruction on its way, not shown yet.
    var images = 0
    /// The slash command it runs, shown as a chip before its arguments.
    var command: PromptCommand? = nil
    var agent: Agent = .claude
    /// The latest instruction: only it says it was delivered.
    var latest = true
    /// Refused or discarded after it was handed over: why, and Send Again.
    var failure: FailedPrompt?
    var canResend = false
    var resend: () -> Void = {}
    var canCancel = false
    /// It waits in the queue, from which the Mac can take it.
    var cancel: (() -> Void)?
    @State private var why = false
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.dynamicTypeSize) private var typeSize

    /// The mark shown: delivered only on the latest.
    private var mark: Delivery? {
        guard let delivery else { return nil }
        if delivery == .delivered || delivery == .sent { return latest ? delivery : nil }
        return delivery
    }

    var body: some View {
        // At the largest text sizes, the parts of its caption go one below the other.
        let large = typeSize.isAccessibilitySize
        let caption = large
            ? AnyLayout(VStackLayout(alignment: .trailing, spacing: 2)) : AnyLayout(HStackLayout(spacing: 4))
        HStack {
            Spacer(minLength: 40)
            VStack(alignment: .trailing, spacing: 2) {
                if !attachments.isEmpty {
                    AttachmentThumbnails(attachments: attachments)
                        .defaultScrollAnchor(.trailing, for: .alignment)
                }
                if let command {
                    SelectableText(content: .command((agent == .codex ? "$" : "/") + command.name, args: command.args))
                        .fixedSize(horizontal: false, vertical: true)
                        .padding(10)
                        .background(.tint.opacity(colorScheme == .dark ? 0.32 : 0.15), in: RoundedRectangle(cornerRadius: 14))
                } else if !text.isEmpty {
                    SelectableText(content: .plain(text))
                        .fixedSize(horizontal: false, vertical: true)
                        .padding(10)
                        .background(.tint.opacity(colorScheme == .dark ? 0.32 : 0.15), in: RoundedRectangle(cornerRadius: 14))
                }
                // Where it came from only when typed at the Mac: nearly all are a device's,
                // and the app doesn't tell this device's from another's.
                let fromMac = origin == .pc
                let withImages = images > 0 || (failure?.images ?? 0) > 0
                // The button beside what it is about, apart from it for VoiceOver.
                let row = large
                    ? AnyLayout(VStackLayout(alignment: .trailing, spacing: 0)) : AnyLayout(HStackLayout(spacing: 10))
                row {
                    caption {
                        if withImages {
                            Label("With images", systemImage: "photo").labelStyle(.titleAndIcon)
                            if !large, fromMac || mark != nil { Text(verbatim: "·").accessibilityHidden(true) }
                        }
                        if fromMac { Text("Mac") }
                        if let mark {
                            if !large, fromMac { Text(verbatim: "·").accessibilityHidden(true) }
                            Label(failure.map { $0.count > 1 ? String(localized: "Not delivered · \($0.count) times") : mark.text }
                                      ?? mark.text,
                                  systemImage: mark.symbol)
                                .labelStyle(.titleAndIcon)
                                .fixedSize(horizontal: false, vertical: true)
                                .foregroundStyle(mark.style)
                        }
                    }
                    .font(.caption2).foregroundStyle(.secondary)
                    .accessibilityElement(children: .combine)
                    if let cancel {
                        Button(action: cancel) { Text("Cancel").frame(minWidth: 44, minHeight: 44, alignment: .trailing) }
                            .font(.caption.weight(.semibold))
                            .buttonStyle(.borderless)
                            .disabled(!canCancel)
                            // Its touch area reaches past the line.
                            .padding(.vertical, -14)
                    }
                }
                if let failure {
                    let buttons = large
                        ? AnyLayout(VStackLayout(alignment: .trailing, spacing: 0)) : AnyLayout(HStackLayout(spacing: 12))
                    buttons {
                        if let reason = failure.reason {
                            Button { why = true } label: { Text("Why").frame(minWidth: 44, minHeight: 44) }
                                .accessibilityHint(reason)
                                .popover(isPresented: $why) {
                                    Text(reason)
                                        .font(.footnote)
                                        .padding()
                                        .frame(idealWidth: 280)
                                        .fixedSize(horizontal: false, vertical: true)
                                        .presentationCompactAdaptation(.popover)
                                }
                        }
                        // Its images aren't kept here: those are added again in the composer.
                        if failure.resendable {
                            Button(action: resend) { Text("Send Again").frame(minHeight: 44) }.disabled(!canResend)
                        }
                    }
                    .font(.caption.weight(.semibold))
                    .buttonStyle(.borderless)
                    // Close under the mark it goes with: the buttons' height is room to touch.
                    .padding(.vertical, -10)
                }
            }
        }
    }
}

extension Delivery {
    /// Calm: green is not used; colour says only that something went otherwise.
    fileprivate var style: AnyShapeStyle {
        switch self {
        case .unconfirmed: AnyShapeStyle(Color.warningText)
        case .notDelivered: AnyShapeStyle(Color.badText)
        default: AnyShapeStyle(.secondary)
        }
    }
}

/// Above the composer: what the session does now, in one line. The running turn and for
/// how long, with what else runs behind a tap; or why nothing can be sent (not connected,
/// ended, restarting). Absent when there is nothing to say.
private struct StatusLine: View {
    let host: HostConnection
    let session: SessionModel
    /// The user closed the connection to this Mac.
    let closed: Bool
    let showTasks: () -> Void
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.dynamicTypeSize) private var typeSize

    private var summary: SessionSummary { session.summary }

    /// What else runs: its background tasks and subagents.
    private var others: Int { BackgroundTasks.named(in: summary).count }

    /// What runs now, not scheduled for later.
    private var running: Int { BackgroundTasks.named(in: summary).count { $0.state == .running } }

    var body: some View {
        Group {
            if let side = host.outdated, host.state != .online {
                line(Text(host.update(side)), icon: Image(systemName: "arrow.down.circle"))
            } else if host.state != .online {
                // The header says it isn't connected: here, why, or how far connecting has got.
                line(Text(ConnectionText.detail(host, closed: closed) ?? ConnectionText.title(host)), dot: dotColor)
            } else if summary.section == .ended {
                line(Text(session.endedText(in: host)))
            } else if summary.launchRestarting {
                if summary.launchRestartReason == "compact" {
                    line(Text("Compacting the conversation…"), icon: ProgressView().controlSize(.mini))
                } else {
                    line(Text("Restarting with the new settings…"), icon: ProgressView().controlSize(.mini))
                }
            } else if let activity = session.activity, !(activity == .approval && session.approval != nil && others == 0) {
                activityLine(activity)
            } else if others > 0 {
                Button(action: showTasks) {
                    if running == 0 {
                        line(Text("\(others) scheduled"), icon: Image(systemName: "clock"), more: true)
                    } else if session.turnStopped {
                        // A Stop ends the turn, and leaves these.
                        line(Text("\(running) still running in the background"), icon: Image(systemName: "square.stack.3d.up"),
                             more: true)
                    } else {
                        line(Text("\(running) running in the background"), icon: Image(systemName: "square.stack.3d.up"),
                             more: true)
                    }
                }
                .buttonStyle(.plain)
                .accessibilityHint("Opens Background Tasks")
            }
        }
    }

    private var dotColor: Color {
        switch host.state {
        case .failed: .red
        case .connecting: .orange
        default: .secondary
        }
    }

    private func line(_ text: Text, dot: Color? = nil, icon: (some View)? = Optional<EmptyView>.none, more: Bool = false)
        -> some View
    {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            if let dot {
                Circle().fill(dot).frame(width: 7, height: 7).alignmentGuide(.firstTextBaseline) { $0[.bottom] - 1 }
                    .accessibilityHidden(true)
            }
            if let icon { icon.accessibilityHidden(true) }
            text.lineLimit(typeSize.isAccessibilitySize ? nil : 2)
            Spacer(minLength: 0)
            if more { Image(systemName: "chevron.right").foregroundStyle(.tertiary).accessibilityHidden(true) }
        }
        .font(.footnote)
        .foregroundStyle(.secondary)
        .padding(.horizontal, TextStyles.side)
        .padding(.top, 8)
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
    }

    @ViewBuilder
    private func activityLine(_ activity: TurnActivity) -> some View {
        let since = session.activitySince
        let others = others
        // At the largest text sizes the time and the rest go under the state, and wrap.
        let large = typeSize.isAccessibilitySize
        let parts = large
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 2))
            : AnyLayout(HStackLayout(alignment: .firstTextBaseline, spacing: 8))
        let row = TimelineView(.periodic(from: since ?? .now, by: 1)) { context in
            let seconds = since.map { Int(context.date.timeIntervalSince($0)) }
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                indicator(activity)
                parts {
                    Text(activity.brief)
                        .lineLimit(large ? nil : 1)
                        .truncationMode(.middle)
                        .layoutPriority(-1)
                    if let seconds {
                        Text(TurnActivity.elapsed(seconds)).monospacedDigit().fixedSize(horizontal: !large, vertical: false)
                    }
                    if others > 0 {
                        Text("· \(others) more").fixedSize(horizontal: !large, vertical: false)
                    }
                }
                Spacer(minLength: 0)
                if others > 0 { Image(systemName: "chevron.right").foregroundStyle(.tertiary) }
            }
            .font(.footnote)
            .foregroundStyle(.secondary)
            .padding(.horizontal, TextStyles.side)
            .padding(.top, 8)
            .contentShape(Rectangle())
            .accessibilityElement(children: .ignore)
            // The state, not the dots; the time only to the minute, so nothing is read out
            // every second.
            .accessibilityLabel(activity.spoken)
            .accessibilityValue(Self.spokenValue(seconds, others, running: running))
        }
        if others > 0 {
            Button(action: showTasks) { row }
                .buttonStyle(.plain)
                .accessibilityHint("Opens Background Tasks")
        } else {
            row
        }
    }

    private static func spokenValue(_ seconds: Int?, _ others: Int, running: Int) -> String {
        var parts: [String] = []
        if let seconds, case let time = TurnActivity.spokenElapsed(seconds), !time.isEmpty { parts.append(time) }
        if running > 0 { parts.append(String(localized: "\(running) more running")) }
        if others > running { parts.append(String(localized: "\(others - running) scheduled")) }
        return parts.joined(separator: ", ")
    }

    @ViewBuilder
    private func indicator(_ activity: TurnActivity) -> some View {
        switch activity {
        case .approval, .waitingAtMac:
            Image(systemName: "hand.raised")
        case .thinking, .tool, .stopping:
            ThinkingDots(animated: !reduceMotion)
        }
    }
}

/// Three dots, one brighter in turn; all alike when still.
struct ThinkingDots: View {
    let animated: Bool

    var body: some View {
        TimelineView(.animation(minimumInterval: Self.step, paused: !animated)) { context in
            let lit = Self.lit(at: context.date, animated: animated)
            HStack(spacing: 3) {
                ForEach(0..<3, id: \.self) { i in
                    Circle()
                        .frame(width: 5, height: 5)
                        .opacity(i == lit ? 1 : 0.35)
                }
            }
            .animation(animated ? .easeInOut(duration: 0.3) : nil, value: lit)
        }
        .accessibilityHidden(true)
    }

    private static let step = 0.4

    /// The dot brighter at `date`; none when still.
    static func lit(at date: Date, animated: Bool) -> Int? {
        guard animated else { return nil }
        return Int((date.timeIntervalSinceReferenceDate / step).rounded(.down)) % 3
    }
}

/// Under the title: the agent, where it runs (a Mac-started one), and the directory; while
/// the Mac isn't connected, that instead.
struct SessionHeader: View {
    let host: HostConnection
    let session: SessionModel

    var body: some View {
        let s = session.summary
        let online = host.state == .online
        let lead = [s.agent.displayName, s.place].compactMap { $0 }.joined(separator: " · ")
        let home = SessionModel.home(of: s.cwd)
        VStack(spacing: 0) {
            Text(session.title).font(.headline).lineLimit(1)
            Group {
                if online {
                    HStack(spacing: 0) {
                        Text(verbatim: lead + " · ").fixedSize()
                        Text(verbatim: Self.short(home.path)).truncationMode(.head)
                            // Whole, should VoiceOver reach it alone.
                            .accessibilityLabel(Text(verbatim: home.path))
                        if home.worktree { Text(verbatim: " · " + String(localized: "Worktree")).fixedSize() }
                    }
                } else {
                    Text(verbatim: "\(s.agent.displayName) · \(ConnectionText.title(host))")
                        .foregroundStyle(Color.warningText)
                }
            }
            .font(.caption2)
            .foregroundStyle(.secondary)
            .lineLimit(1)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityAddTraits(.isHeader)
        .accessibilityLabel(session.title)
        .accessibilityValue([lead, home.path, home.worktree ? String(localized: "Worktree") : nil, online ? nil : ConnectionText.title(host)].compactMap { $0 }.joined(separator: ", "))
    }

    /// The path with the home directory as `~`, as a Mac's are (`/Users/<name>`).
    static func short(_ path: String) -> String {
        // "", "Users", the name, and the rest if any.
        let parts = path.split(separator: "/", maxSplits: 3, omittingEmptySubsequences: false)
        guard parts.count >= 3, parts[0].isEmpty, parts[1] == "Users", !parts[2].isEmpty else { return path }
        return parts.count == 3 || parts[3].isEmpty ? "~" : "~/" + parts[3]
    }
}

/// Which tool calls show their details, and the diff shown on the whole screen: kept for the
/// screen, not by each row, because a row is made anew as the calls before it fold.
@MainActor @Observable final class OpenTools {
    struct Diff: Identifiable {
        let id: String
        let title: String
        let diff: String
        let detail: JSONValue?
    }

    var rows: Set<String> = []
    var fullScreen: Diff?
}

extension View {
    /// The tool calls in this view open as `tools` says.
    func opensTools(_ tools: OpenTools) -> some View {
        @Bindable var tools = tools
        return environment(tools).sheet(item: $tools.fullScreen) {
            DiffSheet(title: $0.title, diff: $0.diff, detail: $0.detail)
        }
    }
}

/// Tool calls next to each other: one outlined box, a line between them.
struct ToolGroup: View {
    let items: [TimelineItem]
    let cwd: String
    @Environment(\.displayScale) private var scale

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            ForEach(Array(items.enumerated()), id: \.element.id) { index, item in
                if index > 0 { Divider() }
                if case .tool(let tool) = item.kind {
                    ToolRow(id: item.id, tool: tool, cwd: cwd).padding(10)
                }
            }
        }
        .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(Color(.separator), lineWidth: 1 / scale))
    }
}

/// Tool calls in one line (a turn's that has ended, or finished ones next to each other): how
/// many, the files they edited and the lines changed, and how many failed or were denied. Tapping shows them.
private struct FoldedTools: View {
    let fold: TimelineEntry.Fold
    let cwd: String
    @Binding var open: Bool
    @Environment(\.displayScale) private var scale

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Button {
                withAnimation { open.toggle() }
            } label: {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    icon
                    Text(Self.text(fold)).foregroundStyle(.secondary)
                    if fold.files > 0 {
                        HStack(spacing: 6) {
                            Text("+\(fold.added)").foregroundStyle(Color.goodText)
                            Text("−\(fold.removed)").foregroundStyle(Color.badText)
                        }
                        .fixedSize()
                    }
                    Spacer(minLength: 0)
                    Image(systemName: "chevron.right")
                        .rotationEffect(.degrees(open ? 90 : 0))
                        .foregroundStyle(.tertiary)
                }
                .font(.footnote)
                .padding(10)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(Color(.separator), lineWidth: 1 / scale))
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(Self.spoken(fold))
            .accessibilityHint(open ? "Hides the details" : "Shows the details")
            .accessibilityAddTraits(.isButton)
            if open {
                ForEach(TimelineEntry.group(fold.items[...])) { entry in
                    switch entry {
                    case .tools(let items): ToolGroup(items: items, cwd: cwd)
                    case let .notice(item, times): NoticeRow(item: item, times: times)
                    case .item(let item): TimelineRow(item: item)
                    case .folded: EmptyView()
                    }
                }
            }
        }
    }

    @ViewBuilder private var icon: some View {
        if fold.failed > 0 {
            Image(systemName: "xmark.circle").foregroundStyle(Color.badText)
        } else if fold.denied > 0 {
            Image(systemName: "hand.raised").foregroundStyle(Color.warningText)
        } else {
            Image(systemName: "checkmark.circle").foregroundStyle(.secondary)
        }
    }

    /// "5 tools · 1 file edited · 1 failed".
    static func text(_ fold: TimelineEntry.Fold) -> String {
        var parts = [String(localized: "\(fold.tools) tools")]
        if fold.files == 1 {
            parts.append(String(localized: "1 file edited"))
        } else if fold.files > 1 {
            parts.append(String(localized: "\(fold.files) files edited"))
        }
        if fold.failed > 0 { parts.append(String(localized: "\(fold.failed) failed")) }
        if fold.denied > 0 { parts.append(String(localized: "\(fold.denied) denied")) }
        return parts.joined(separator: " · ")
    }

    static func spoken(_ fold: TimelineEntry.Fold) -> String {
        var parts = [text(fold).replacingOccurrences(of: " · ", with: ", ")]
        if fold.files > 0 {
            parts.append(String(localized: "\(fold.added) lines added"))
            parts.append(String(localized: "\(fold.removed) lines removed"))
        }
        return parts.joined(separator: ", ")
    }
}

/// One tool call: its name and what it is about, and how it went; tapping shows its diff, or
/// its input and output.
private struct ToolRow: View {
    /// Its timeline item's.
    let id: String
    let tool: TimelineItem.Tool
    let cwd: String
    @Environment(OpenTools.self) private var open
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        // At the largest text sizes, its parts go one below the other.
        let large = typeSize.isAccessibilitySize
        let parts = large ? AnyLayout(VStackLayout(alignment: .leading, spacing: 2)) : AnyLayout(HStackLayout(spacing: 6))
        let expanded = open.rows.contains(id)
        VStack(alignment: .leading, spacing: 6) {
            Button {
                withAnimation {
                    if expanded { open.rows.remove(id) } else { open.rows.insert(id) }
                }
            } label: {
                HStack(spacing: 6) {
                    status
                    parts {
                        Text(tool.name).bold().lineLimit(expanded ? nil : 1)
                        Text(tool.about(under: cwd)).foregroundStyle(.secondary)
                            // Both ends of a path say something.
                            .lineLimit(expanded ? nil : large ? 2 : 1).truncationMode(.middle)
                        if let diff = tool.diff {
                            let s = UnifiedDiff.stats(UnifiedDiff.parse(diff))
                            HStack(spacing: 6) {
                                Text("+\(s.added)").foregroundStyle(Color.goodText)
                                Text("−\(s.removed)").foregroundStyle(Color.badText)
                            }
                            .fixedSize()
                        }
                    }
                    Spacer(minLength: 0)
                    Image(systemName: "chevron.right")
                        .rotationEffect(.degrees(expanded ? 90 : 0))
                        .foregroundStyle(.tertiary)
                }
                .font(.footnote)
                // All of the row, its empty part too.
                .padding(8)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .padding(-8)
            .accessibilityLabel(tool.spoken)
            .accessibilityValue(tool.spokenState)
            .accessibilityHint(expanded ? "Hides the details" : "Shows the details")
            if let image = tool.image {
                AttachmentThumbnails(attachments: [image])
            }
            if expanded {
                if let diff = tool.diff {
                    DiffView(diff, detail: tool.diffDetail)
                    Button("Full Screen", systemImage: "arrow.up.left.and.arrow.down.right") {
                        open.fullScreen = .init(id: id, title: tool.about(under: cwd), diff: diff, detail: tool.diffDetail)
                    }
                    .font(.caption)
                    .buttonStyle(.borderless)
                    .frame(maxWidth: .infinity, alignment: .trailing)
                } else {
                    CodeBlockView(language: String(localized: "Input"), code: tool.input.pretty)
                }
                if let excerpt = tool.excerpt, !excerpt.isEmpty {
                    CodeBlockView(language: String(localized: "Output"), code: excerpt)
                }
            }
        }
    }

    @ViewBuilder
    private var status: some View {
        switch tool.ok {
        case nil where tool.untold: Image(systemName: "circle.dashed").foregroundStyle(.secondary)
        case nil: ProgressView().controlSize(.mini)
        case true?: Image(systemName: "checkmark.circle").foregroundStyle(.secondary)
        case false? where tool.denied: Image(systemName: "hand.raised").foregroundStyle(Color.warningText)
        case false?: Image(systemName: "xmark.circle").foregroundStyle(Color.badText)
        }
    }
}

/// A diff on the whole screen: long lines scroll, or wrap.
private struct DiffSheet: View {
    let title: String
    let diff: String
    let detail: JSONValue?
    @State private var wrap = false
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            ScrollView {
                DiffView(diff, detail: detail, wrap: wrap, whole: true).padding()
            }
            .navigationTitle(title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Toggle(isOn: $wrap) {
                        Label("Wrap Lines", systemImage: "text.alignleft")
                    }
                    .toggleStyle(.button)
                }
                ToolbarItem(placement: .topBarTrailing) { Button(role: .close) { dismiss() } }
            }
        }
    }
}

extension TimelineItem.Tool {
    /// What the call is about: the Mac's summary, without the tool's name it starts with.
    var about: String {
        guard summary.hasPrefix(name) else { return summary }
        let rest = summary.dropFirst(name.count)
        guard let next = rest.first else { return "" }
        return rest.hasPrefix(": ") ? String(rest.dropFirst(2)) : next == " " ? String(rest.dropFirst()) : summary
    }

    /// `about`, shortened for a tool whose summary is a file's path (Read, Edit…): relative
    /// to `cwd` when the file is under it ("src/cart.ts"), since the session's screen names
    /// its directory. Other summaries (a search pattern, a command) stay as they are, as do
    /// VoiceOver and the expanded input.
    func about(under cwd: String) -> String {
        guard Self.pathTools.contains(name) else { return about }
        return Self.relative(about, under: cwd) ?? about
    }

    /// The tools whose summary is their name, then the file's path (`tool_summary` on the Mac).
    static let pathTools: Set<String> = ["Read", "Write", "Edit", "MultiEdit", "NotebookEdit"]

    /// `path` relative to `cwd`, when it is cleanly under it: no empty, `.` or `..` part after
    /// it. Nil otherwise, and under `/`, where every path is (relative, it would only lose its
    /// leading slash).
    static func relative(_ path: String, under cwd: String) -> String? {
        var base = cwd
        while base.count > 1, base.hasSuffix("/") { base.removeLast() }
        guard base.hasPrefix("/"), base != "/", path.hasPrefix(base + "/") else { return nil }
        let rest = String(path.dropFirst(base.count + 1))
        let parts = rest.split(separator: "/", omittingEmptySubsequences: false)
        guard !parts.contains(where: { $0.isEmpty || $0 == "." || $0 == ".." }) else { return nil }
        return rest
    }

    /// What VoiceOver reads for the row: what it is about, and the whole command when the
    /// tool runs one.
    var spoken: String {
        var parts = about.isEmpty ? [] : [about]
        if case .object(let o) = input, case .string(let command)? = o["command"], !command.isEmpty {
            // The summary may be the command's own start.
            if let first = parts.first, command.hasPrefix(first.hasSuffix("…") ? String(first.dropLast()) : first) { parts = [] }
            parts.append(command)
        }
        return parts.isEmpty ? name : "\(name): " + parts.joined(separator: ", ")
    }

    /// How it goes, and the size of its change.
    var spokenState: String {
        let state = switch ok {
        case nil where untold: String(localized: "Ended", comment: "A background task, when how it ended isn't known")
        case nil: String(localized: "Running")
        case true?: String(localized: "Done")
        case false?: String(localized: "Failed")
        }
        var parts = [state]
        if let diff {
            let s = UnifiedDiff.stats(UnifiedDiff.parse(diff))
            parts.append(String(localized: "\(s.added) lines added"))
            parts.append(String(localized: "\(s.removed) lines removed"))
        }
        return parts.joined(separator: ", ")
    }
}

extension JSONValue {
    /// The whole value as indented JSON.
    var json: String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        return (try? encoder.encode(self)).flatMap { String(data: $0, encoding: .utf8) } ?? ""
    }

    /// Indented JSON, for showing a tool's input.
    var pretty: String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        if case .object(let o) = self, o.count == 1, case .string(let s)? = o.values.first {
            return s
        }
        return (try? encoder.encode(self)).flatMap { String(data: $0, encoding: .utf8) } ?? ""
    }
}
