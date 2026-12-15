import RCAKit
import SwiftUI

/// One session: the timeline, the open approval and the composer.
struct SessionView: View {
    let host: HostConnection
    let session: SessionModel
    @State private var error: String?
    @Environment(AppLock.self) private var lock
    @State private var openOnMac = false
    @State private var confirmingEnd = false
    @State private var voice = VoiceInput()
    @State private var reader = ReplyReader()
    @State private var handsFree = 0
    @Environment(\.scenePhase) private var scenePhase
    @Environment(AppModel.self) private var model

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 12) {
                    ForEach(session.items) { item in
                        TimelineRow(item: item).id(item.id)
                    }
                }
                .padding()
            }
            .defaultScrollAnchor(.bottom)
            .onChange(of: session.items.last?.id) { _, last in
                if let last { withAnimation { proxy.scrollTo(last, anchor: .bottom) } }
            }
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            VStack(spacing: 0) {
                if let approval = session.approval {
                    ApprovalCard(approval: approval, agent: session.summary.agent,
                                 projectDir: session.summary.cwd,
                                 // Connected, and caught up since: a decision can reach the Mac.
                                 actionable: host.state == .online && session.approvalActionable) { decision, reason in
                        await decide(approval, decision, reason)
                    }
                    .id(approval.n)
                    .padding(.horizontal)
                    .padding(.bottom, 8)
                }
                Composer(session: session, host: host, online: host.state == .online && session.summary.rc, voice: voice,
                         handsFree: handsFree)
            }
            .background(.bar)
        }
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
            if session.summary.rc, session.summary.status != .closed {
                ToolbarItem(placement: .secondaryAction) {
                    if model.liveActivities.tracking(host: host.id, session: session.id) {
                        Button("Stop Tracking on Lock Screen", systemImage: "rectangle.badge.xmark") {
                            model.liveActivities.end(host: host.id, session: session.id)
                        }
                    } else {
                        Button("Track on Lock Screen", systemImage: "rectangle.badge.checkmark") {
                            if !model.liveActivities.start(session, on: host, byHand: true) {
                                error = model.liveActivities.refusal
                            }
                        }
                    }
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
        .onChange(of: lock.locked) { _, locked in
            // Nothing stays above the lock screen.
            if locked {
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

    private func decide(_ approval: Event.ApprovalRequest, _ decision: Decision, _ reason: String?) async {
        guard await AppLock.confirmApproval() else { return }
        // Authentication takes a while: the connection may have dropped and come back, with
        // the replay still under way, or the request been answered meanwhile. Then nothing is
        // sent, and the card shows what is current.
        guard host.state == .online, session.canAnswer(approval) else { return }
        do {
            // Bound to what the card showed: a request that changed since is refused.
            let result = try await host.send(
                .approvalDecide(
                    session: session.id, n: approval.n, decision: decision, reason: reason, digest: approval.digest))
            // For example: allowed once, because no session-wide rule could be made.
            if let message = result.message { session.localNotice(message) }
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
            self.error = String(describing: error)
        }
    }

    private func run(_ op: Command.Op) {
        Task {
            do {
                // A stop with nothing to stop, or one already under way, says so.
                let result = try await host.send(op)
                if let message = result.message { session.localNotice(message) }
            } catch {
                self.error = LaunchRefusal.Kind(op).map { LaunchRefusal.text(error, for: $0) } ?? String(describing: error)
            }
        }
    }
}

private struct TimelineRow: View {
    let item: TimelineItem

    var body: some View {
        switch item.kind {
        case let .user(text, origin, attachments):
            HStack {
                Spacer(minLength: 40)
                VStack(alignment: .trailing, spacing: 2) {
                    if !attachments.isEmpty {
                        AttachmentThumbnails(attachments: attachments)
                    }
                    if !text.isEmpty {
                        Text(text)
                            .textSelection(.enabled)
                            .padding(10)
                            .background(.tint.opacity(0.15), in: RoundedRectangle(cornerRadius: 14))
                    }
                    Text(origin == .device ? "this iPhone" : "Mac")
                        .font(.caption2).foregroundStyle(.secondary)
                }
            }
        case let .assistant(markdown, final):
            MarkdownView(markdown, secondary: !final)
        case .tool(let tool):
            ToolRow(tool: tool)
        case let .notice(text, level):
            Text(text)
                .font(.caption)
                .foregroundStyle(level == .error ? .red : level == .warn ? .orange : .secondary)
                .frame(maxWidth: .infinity)
        }
    }
}

private struct ToolRow: View {
    let tool: TimelineItem.Tool
    @State private var expanded = false

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Button {
                withAnimation { expanded.toggle() }
            } label: {
                HStack(spacing: 6) {
                    status
                    Text(tool.name).bold()
                    Text(tool.summary).foregroundStyle(.secondary).lineLimit(1)
                    if let diff = tool.diff {
                        let s = UnifiedDiff.stats(UnifiedDiff.parse(diff))
                        Text("+\(s.added)").foregroundStyle(.green)
                        Text("−\(s.removed)").foregroundStyle(.red)
                    }
                    Spacer(minLength: 0)
                    Image(systemName: expanded ? "chevron.up" : "chevron.down")
                        .foregroundStyle(.tertiary)
                }
                .font(.footnote)
            }
            .buttonStyle(.plain)
            .accessibilityLabel("\(tool.name): \(tool.summary)")
            if let image = tool.image {
                AttachmentThumbnails(attachments: [image])
            }
            if expanded {
                if let diff = tool.diff {
                    DiffView(diff)
                } else {
                    CodeBlockView(language: "input", code: tool.input.pretty)
                }
                if let excerpt = tool.excerpt, !excerpt.isEmpty {
                    CodeBlockView(language: "output", code: excerpt)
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
        case true?: Image(systemName: "checkmark.circle").foregroundStyle(.green)
        case false?: Image(systemName: "xmark.circle").foregroundStyle(.red)
        }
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
