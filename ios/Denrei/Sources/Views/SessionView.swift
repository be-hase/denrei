import DenreiKit
import SwiftUI

/// One session: the timeline, the open approval and the composer.
struct SessionView: View {
    let host: HostConnection
    let session: SessionModel
    @State private var error: String?
    @Environment(AppLock.self) private var lock
    @State private var openOnMac = false
    @State private var confirmingEnd = false
    @State private var showingSettings = false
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
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 12) {
                    ForEach(session.items) { item in
                        TimelineRow(item: item, delivery: session.delivery(of: item), cwd: session.summary.cwd).id(item.id)
                    }
                    // This device's instructions on their way, then what the turn is doing.
                    ForEach(session.pending) { prompt in
                        UserBubble(text: prompt.text, origin: .device, delivery: prompt.delivery, images: prompt.images)
                            .id(prompt.id)
                    }
                    if let activity = session.activity {
                        ActivityRow(activity: activity, since: session.turnSince, timeOnly: session.toolShownLast)
                            .id("activity")
                    }
                    if session.summary.rc, !session.summary.background.isEmpty || !session.summary.subagents.isEmpty {
                        RunningRow(summary: session.summary).id("running")
                    }
                    Color.clear.frame(height: 0).id(Self.end)
                }
                .padding()
            }
            .defaultScrollAnchor(.bottom)
            // The lazy rows' heights are only guessed at first, which at large text sizes can
            // leave the end short of the bottom: once they are laid out, go to the end.
            .task {
                try? await Task.sleep(for: .milliseconds(300))
                proxy.scrollTo(Self.end, anchor: .bottom)
            }
            .onChange(of: TimelineEnd(last: session.items.last?.id, pending: session.pending.map(\.id),
                                      activity: session.activity != nil)) { _, _ in
                withAnimation { proxy.scrollTo(Self.end, anchor: .bottom) }
            }
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            VStack(spacing: 0) {
                if let side = host.outdated {
                    // Nothing goes to the Mac until one side is updated.
                    Label(host.update(side), systemImage: "arrow.down.circle")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .padding(.vertical, 6)
                        .padding(.horizontal)
                }
                if session.summary.launchRestarting {
                    HStack(spacing: 8) {
                        ProgressView()
                        Text("Restarting with the new settings…")
                    }
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .padding(.vertical, 6)
                    .accessibilityElement(children: .combine)
                }
                if let approval = session.approval {
                    ApprovalCard(approval: approval, agent: session.summary.agent,
                                 projectDir: session.summary.cwd,
                                 // Connected, and caught up since: a decision can reach the Mac.
                                 actionable: host.state == .online && session.approvalActionable,
                                 available: height > 0 ? height - composerHeight - 24 : .infinity) { decision, reason in
                        await decide(approval, decision, reason)
                    }
                    .id(approval.n)
                    .padding(.horizontal)
                    .padding(.bottom, 8)
                }
                Composer(session: session, host: host, online: host.state == .online && session.summary.rc, voice: voice,
                         handsFree: handsFree)
                    .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { composerHeight = $0 }
            }
            .background(.bar)
        }
        .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { height = $0 }
    }

    var body: some View {
        timeline
        .environment(host)
        .navigationTitle(session.title)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .principal) {
                VStack(spacing: 0) {
                    Text(session.title).font(.headline).lineLimit(1)
                    Text(session.summary.cwd).font(.caption2).foregroundStyle(.secondary).lineLimit(1)
                        .truncationMode(.head)
                }
            }
            ToolbarItem(placement: .topBarTrailing) {
                if session.summary.rc, session.summary.turn == .running || session.summary.turn == .awaitingApproval {
                    Button("Stop", systemImage: "stop.circle.fill", role: .destructive) {
                        run(.turnStop(session: session.id))
                    }
                    .tint(.red)
                } else if session.summary.turn == .stopping {
                    ProgressView()
                }
            }
            if session.hasSettings {
                ToolbarItem(placement: .secondaryAction) {
                    // Open also while it can't change: the sheet shows the settings, and why.
                    Button("Settings…", systemImage: "slider.horizontal.3") { showingSettings = true }
                }
            }
            if session.summary.attachHint != nil {
                ToolbarItem(placement: .secondaryAction) {
                    Button("Open on Mac", systemImage: "desktopcomputer") { openOnMac = true }
                }
            }
            if session.endable(in: host) {
                ToolbarItem(placement: .secondaryAction) {
                    Button("End Session", systemImage: "xmark.circle", role: .destructive) { confirmingEnd = true }
                        .disabled(host.state != .online)
                }
            }
        }
        .sheet(isPresented: $openOnMac) {
            if let hint = session.summary.attachHint {
                OpenOnMacSheet(agent: session.summary.agent, hint: hint)
            }
        }
        .sheet(isPresented: $showingSettings) {
            LaunchSettingsSheet(host: host, session: session)
        }
        .onChange(of: lock.locked) { _, locked in
            // Nothing stays above the lock screen.
            if locked {
                showingSettings = false
                openOnMac = false
                confirmingEnd = false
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
            // Closed, or no longer controlled from here: nothing more is read or heard.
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
        .confirmationDialog("End this session?", isPresented: $confirmingEnd, titleVisibility: .visible) {
            Button("End", role: .destructive) { run(host.endCommand(session: session.id)) }
        } message: {
            Text("This stops its current turn and its agent on the Mac.")
        }
        .alert("Couldn't do that", isPresented: Binding(get: { error != nil }, set: { if !$0 { error = nil } })) {
            Button("OK") {}
        } message: {
            Text(error ?? "")
        }
    }

    /// Open and controlled from devices: replies are read and instructions heard.
    private var live: Bool { session.summary.status == .active && session.summary.rc }

    /// Nothing is read or heard once the session isn't shown.
    private func quiet() {
        reader.stop()
        // What was heard so far stays, in the composer, to look at.
        let heard = voice.draft.trimmingCharacters(in: .whitespacesAndNewlines)
        if voice.active, !heard.isEmpty { session.draft = session.draft.appending(dictation: heard) }
        voice.cancel()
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
                    ? String(localized: "This request went back to the Mac. Answer it at the Mac.")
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

    private func run(_ op: Command.Op) {
        Task {
            do {
                // A stop with nothing to stop, or one already under way, says so.
                let result = try await host.send(op)
                if let message = result.message { session.localNotice(message.userText) }
            } catch {
                self.error = LaunchRefusal.Kind(op).map { LaunchRefusal.text(error, for: $0) } ?? error.userText
            }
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

private struct TimelineRow: View {
    let item: TimelineItem
    let delivery: Delivery?
    /// The session's directory, which its tools' paths are shown relative to.
    let cwd: String

    var body: some View {
        switch item.kind {
        case let .user(text, origin, attachments):
            UserBubble(text: text, origin: origin, delivery: delivery, attachments: attachments)
        case let .assistant(markdown, final):
            MarkdownView(markdown, secondary: !final)
        case .tool(let tool):
            ToolRow(tool: tool, cwd: cwd)
        case let .notice(text, level):
            Text(text)
                .font(.caption)
                .foregroundStyle(level == .error ? AnyShapeStyle(Color.badText) : level == .warn ? AnyShapeStyle(Color.warningText) : AnyShapeStyle(.secondary))
                .frame(maxWidth: .infinity)
        }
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
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.dynamicTypeSize) private var typeSize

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
                if !text.isEmpty {
                    Text(text)
                        .textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)
                        .padding(10)
                        .background(.tint.opacity(colorScheme == .dark ? 0.32 : 0.15), in: RoundedRectangle(cornerRadius: 14))
                }
                // Where it came from only when typed at the Mac: nearly all are a device's,
                // and the app doesn't tell this device's from another's.
                let fromMac = origin == .pc
                caption {
                    if images > 0 {
                        Label("With images", systemImage: "photo").labelStyle(.titleAndIcon)
                        if !large, fromMac || delivery != nil { Text(verbatim: "·").accessibilityHidden(true) }
                    }
                    if fromMac { Text("Mac") }
                    if let delivery {
                        if !large, fromMac { Text(verbatim: "·").accessibilityHidden(true) }
                        Label(delivery.text, systemImage: delivery.symbol)
                            .labelStyle(.titleAndIcon)
                            .foregroundStyle(delivery.style)
                    }
                }
                .font(.caption2).foregroundStyle(.secondary)
                .accessibilityElement(children: .combine)
            }
        }
    }
}

extension Delivery {
    fileprivate var style: AnyShapeStyle {
        switch self {
        case .delivered: AnyShapeStyle(Color.goodText)
        case .unconfirmed: AnyShapeStyle(Color.warningText)
        case .notDelivered: AnyShapeStyle(Color.badText)
        default: AnyShapeStyle(.secondary)
        }
    }
}

/// What the running turn is doing, at the end of the timeline: thinking, a tool running, or
/// waiting for an approval, and for how long. Calm: small, secondary, and still with Reduce
/// Motion.
struct ActivityRow: View {
    let activity: TurnActivity
    /// When the turn started; nil when not known.
    let since: Date?
    /// The tool's row just above says what runs: only the time, then.
    var timeOnly = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        TimelineView(.periodic(from: since ?? .now, by: 1)) { context in
            let seconds = since.map { Int(context.date.timeIntervalSince($0)) }
            // At the largest sizes the time goes under the state, which then wraps in full.
            let large = typeSize.isAccessibilitySize
            let layout = large
                ? AnyLayout(VStackLayout(alignment: .leading, spacing: 2))
                : AnyLayout(HStackLayout(alignment: .firstTextBaseline, spacing: 8))
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                indicator
                layout {
                    if !timeOnly {
                        Text(activity.text)
                            .lineLimit(large ? nil : 1)
                            .truncationMode(.middle)
                            .fixedSize(horizontal: false, vertical: large)
                    }
                    if let seconds {
                        Text(TurnActivity.elapsed(seconds))
                            .monospacedDigit()
                            .fixedSize()
                    }
                }
                Spacer(minLength: 0)
            }
            .font(.footnote)
            .foregroundStyle(.secondary)
            .accessibilityElement(children: .ignore)
            // The state, not the dots; the time only to the minute, so nothing is read out
            // every second.
            .accessibilityLabel(activity.spoken)
            .accessibilityValue(seconds.map(TurnActivity.spokenElapsed) ?? "")
        }
    }

    @ViewBuilder
    private var indicator: some View {
        switch activity {
        case .approval:
            Image(systemName: "hand.raised")
        case .thinking, .tool, .stopping:
            ThinkingDots(animated: !reduceMotion)
        }
    }
}

/// What a session runs besides its turn: its subagents, and the background tasks a turn left
/// running.
struct RunningRow: View {
    let summary: SessionSummary

    private struct Entry: Identifiable {
        var id: String
        var icon: String
        var text: String
    }

    private var entries: [Entry] {
        let tasks = summary.background.map { task in
            Entry(id: "task-" + task.id, icon: task.kind == "subagent" ? "person.2" : "terminal",
                  text: task.kind == "subagent"
                      ? Self.subagent(task.agentType, task.description)
                      : task.description.isEmpty
                          ? String(localized: "A background command")
                          : String(localized: "In the background: \(task.description)"))
        }
        // The subagents of the running turn; a background one is listed above.
        let subagents = summary.subagents.filter { a in !summary.background.contains { $0.id == a.id } }.map {
            Entry(id: "subagent-" + $0.id, icon: "person.2", text: Self.subagent($0.agentType, ""))
        }
        return tasks + subagents
    }

    private static func subagent(_ type: String?, _ description: String) -> String {
        switch (type, description.isEmpty) {
        case (let type?, false): String(localized: "Subagent (\(type)): \(description)")
        case (let type?, true): String(localized: "Subagent (\(type))")
        case (nil, false): String(localized: "Subagent: \(description)")
        case (nil, true): String(localized: "Subagent")
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            ForEach(entries) { entry in
                Label {
                    Text(entry.text).lineLimit(2).truncationMode(.middle)
                } icon: {
                    Image(systemName: entry.icon)
                }
            }
            if summary.resumesByItself, summary.turn == .idle {
                Text("The agent goes on when its subagents finish. What you send is delivered after that.")
            }
        }
        .font(.footnote)
        .foregroundStyle(.secondary)
        .accessibilityElement(children: .combine)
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

private struct ToolRow: View {
    let tool: TimelineItem.Tool
    let cwd: String
    @State private var expanded = false
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        // At the largest text sizes, its parts go one below the other.
        let large = typeSize.isAccessibilitySize
        let parts = large ? AnyLayout(VStackLayout(alignment: .leading, spacing: 2)) : AnyLayout(HStackLayout(spacing: 6))
        VStack(alignment: .leading, spacing: 6) {
            Button {
                withAnimation { expanded.toggle() }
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
                    Image(systemName: expanded ? "chevron.up" : "chevron.down")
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
                } else {
                    CodeBlockView(language: String(localized: "Input"), code: tool.input.pretty)
                }
                if let excerpt = tool.excerpt, !excerpt.isEmpty {
                    CodeBlockView(language: String(localized: "Output"), code: excerpt)
                }
            }
        }
        .padding(8)
        .background(.fill.quaternary, in: RoundedRectangle(cornerRadius: 10))
    }

    @ViewBuilder
    private var status: some View {
        switch tool.ok {
        case nil: ProgressView().controlSize(.mini)
        case true?: Image(systemName: "checkmark.circle").foregroundStyle(Color.goodText)
        case false?: Image(systemName: "xmark.circle").foregroundStyle(Color.badText)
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
