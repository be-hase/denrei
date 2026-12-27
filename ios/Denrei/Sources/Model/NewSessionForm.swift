import DenreiKit
import Foundation

/// New Session (docs/spec/07-ios-app.md#new-session) as it is filled in: what is listed, picked and
/// written, and what becomes of what it sends. Its sheet shows it, and says when to load.
@MainActor
@Observable
final class NewSessionForm {
    struct ListKey: Equatable {
        var agent: Agent
        var query: String
    }

    struct Alert: Equatable {
        var text: String
        /// The command of the kept refusal it shows; nil for an error.
        var refusal: String?
    }

    let host: HostConnection
    /// The Mac took what was sent, as the launch of this id: the sheet closes.
    @ObservationIgnored var opens: (String) -> Void = { _ in }

    private(set) var agent = LastAgent.read()
    private(set) var query = ""
    /// The directories listed, for `listed`.
    private(set) var candidates: [LaunchCandidate] = []
    private(set) var cursor: String?
    private(set) var listed: ListKey
    /// Counts the lists asked for: a page that comes back for an older one is dropped.
    private(set) var generation = 0
    private(set) var loading = false
    private(set) var loadError: String?
    /// The Mac's list changed under the cursor, so it was loaded again from the start.
    private(set) var reloaded: String?
    /// A directory of `selectedAgent`'s list.
    private(set) var selected: LaunchCandidate?
    private(set) var selectedAgent: Agent = .claude
    var prompt = ""
    private(set) var launching = false
    private(set) var error: String?
    /// The images of the first prompt.
    private(set) var images = ImageDraft()
    /// Sent and taken: nothing of the form is kept.
    private var taken = false
    /// What was taken is what the form has (`HostConnection.isForm`).
    private var ownTaken = false
    /// Changing the unanswered launch in the form. It stays kept on the host until another
    /// request is sent: one sent unchanged keeps its command id, so the Mac doesn't start it
    /// twice.
    private(set) var editing = false
    /// Worktree as chosen for each agent and directory (or as a request put back had it),
    /// brought back when that directory is picked again for that agent.
    private var worktrees: [String: Bool] = [:]
    /// The settings as set for each agent, by its raw value: from those last launched with.
    private var settings: [String: SettingsDraft] = [:]
    /// What the past conversation picked does at the Mac, while what becomes of that is asked.
    var asking: AtMac?
    /// The past conversations of the directory picked (`launch.history`), and the one picked to
    /// go on with.
    let conversation = ConversationChoice()

    init(host: HostConnection) {
        self.host = host
        listed = ListKey(agent: .claude, query: "")
        listed = ListKey(agent: agent, query: query)
    }

    // MARK: What it shows

    /// What the alert tells: the kept refusal first, then an error.
    var alerted: Alert? {
        if let settled = host.settledLaunch, let refusal = settled.refusal {
            return Alert(text: refusal, refusal: settled.commandID)
        }
        return error.map { Alert(text: $0) }
    }

    /// Launch sends the unanswered request again.
    private var resending: Bool { host.unansweredLaunch != nil && !editing }

    /// The choices can't change while a launch is under way or unanswered.
    var locked: Bool { launching || resending }

    /// The directory picked, for the agent picked.
    var directory: LaunchCandidate? { selectedAgent == agent ? selected : nil }

    /// Each directory's own choice: off until chosen for it.
    var worktree: Bool {
        get { selected.map { $0.git && worktrees[Self.key(agent, $0.path)] == true } ?? false }
        set { if let selected { worktrees[Self.key(agent, selected.path)] = newValue } }
    }

    /// Whether the choice of conversation shows: a directory is picked, and the Mac lists its
    /// past conversations, or one of a request put back is picked.
    var showsHistory: Bool {
        directory != nil && (conversation.picked != nil || host.resumeAgents.contains(agent) && !conversation.unsupported)
    }

    /// Something is written in it.
    var written: Bool { !images.isEmpty || !prompt.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }

    /// Open, for a conversation another Codex has: it is only read here.
    var reads: Bool { !resending && conversation.picked?.mac?.opens == true }

    /// Launch can be tapped.
    var ready: Bool { host.state == .online && images.sendable && (resending || selected != nil && draft.settings != nil) }

    /// The settings for the agent picked.
    var draft: SettingsDraft {
        get {
            var draft = settings[agent.rawValue]
                ?? SettingsDraft(agent: agent, settings: .remembered(for: agent), catalog: host.models[agent] ?? [],
                                 modes: host.permissionModes[agent])
            draft.use(defaultsOf: host, path: directory?.path)
            // What it last ran with isn't known here.
            draft.continues = conversation.picked != nil
            return draft
        }
        set { settings[agent.rawValue] = newValue }
    }

    // MARK: Picking

    func pick(agent: Agent) {
        LastAgent.picked(agent)
        move(to: agent)
    }

    private func move(to agent: Agent) {
        guard agent != self.agent else { return }
        self.agent = agent
        relist()
    }

    func search(_ text: String) {
        guard text != query else { return }
        query = text
        relist()
    }

    /// What was listed for another agent or query can't be picked any more.
    private func relist() {
        generation += 1
        listed = ListKey(agent: agent, query: query)
        reloaded = nil
        loadError = nil
        loading = false
        empty()
        conversation.move(to: nil, of: agent)
    }

    /// Only what is listed can be picked.
    private func empty() {
        candidates = []
        cursor = nil
        pick(nil)
    }

    func pick(_ candidate: LaunchCandidate?) {
        if candidate != nil { selectedAgent = listed.agent }
        guard candidate != selected else { return }
        selected = candidate
        // What was picked in another directory can't be resumed here.
        conversation.move(to: candidate?.path, of: agent)
    }

    /// Changing the unanswered request in the form.
    func change() {
        guard let unanswered = host.unansweredLaunch else { return }
        restore(unanswered)
        editing = true
    }

    func sendAsItWas() { editing = false }

    // MARK: The lists

    func reload() { generation += 1 }

    /// Reconnected after a failed load: it is tried again, and uploads cut off go on.
    func connected() {
        if loadError != nil { reload() }
        images.resume(to: host)
    }

    /// Drafts made before the catalog came take it.
    func use(_ catalogs: [Agent: [AgentModel]]) {
        settings = settings.mapValues { draft in
            var draft = draft
            draft.use(catalogs[draft.agent] ?? draft.catalog)
            draft.listedModes = host.permissionModes[draft.agent] ?? draft.listedModes
            return draft
        }
    }

    /// The first page of the picked directory's past conversations (whenever the directory
    /// changes), or the next.
    func loadHistory(more: Bool, shows: (PastConversation) -> Bool = { _ in true }) async {
        guard let path = directory?.path, host.resumeAgents.contains(agent) else {
            conversation.clear()
            return
        }
        guard more || host.state == .online else {
            conversation.notConnected()
            return
        }
        let agent = agent
        await conversation.load(more: more, shows: shows) { [host] cursor in
            try await host.history(agent: agent, path: path, cursor: cursor)
        }
    }

    /// The first page of `listed` (whenever `generation` moves), or the next.
    func load(more: Bool) async {
        let asked = generation
        let key = listed
        let from = more ? cursor : nil
        if !more { empty() }
        guard host.state == .online else {
            loading = false
            loadError = String(localized: "Not connected to the Mac.")
            return
        }
        loading = true
        loadError = nil
        defer { if generation == asked { loading = false } }
        do {
            let page = try await host.candidates(agent: key.agent, query: key.query, cursor: from)
            guard generation == asked else { return }
            // A page may repeat one the list has, if the Mac's list changed in between.
            let known = Set(candidates.map(\.path))
            candidates += page.candidates.filter { !known.contains($0.path) }
            cursor = page.cursor
            pickKept()
        } catch let failed as HostConnection.CommandFailed where failed.code == "bad_request" && from != nil {
            // The Mac's list changed, and the cursor with it: the list from the start.
            guard generation == asked else { return }
            reloaded = LaunchRefusal.text(failed, for: .candidates)
            generation += 1
        } catch {
            guard generation == asked else { return }
            loadError = LaunchRefusal.text(error, for: .candidates)
        }
    }

    /// Picks the directory of the past conversation kept, and that conversation with it, once
    /// its agent's directories are listed. One not on the pages loaded is listed first: the
    /// Mac checks it as any other.
    private func pickKept() {
        guard let kept = conversation.kept, kept.agent == agent, listed == ListKey(agent: agent, query: ""), !candidates.isEmpty else { return }
        if !candidates.contains(where: { $0.path == kept.candidate.path }) { candidates.insert(kept.candidate, at: 0) }
        pick(candidates.first { $0.path == kept.candidate.path })
        conversation.pickKept()
    }

    // MARK: Launching

    /// Decides what Launch sends as it is tapped (a late answer coming meanwhile can't change
    /// it), then sends it.
    func launch() {
        guard !resending, let mac = conversation.picked?.mac, !mac.opens, let hold = mac.hold else { return launch(taking: nil) }
        // A terminal at the Mac has the conversation: closed there for this, or once it is done.
        if mac.state == .idle { launch(taking: TakeOver(hold: hold)) } else { asking = mac }
    }

    func launch(taking takeOver: TakeOver?) {
        guard !launching else { return }
        // Answered just before the tap: the tap meant sending it again, so it opens instead.
        if !editing, host.unansweredLaunch == nil, let settled = host.settledLaunch, settled.launch != nil {
            show(settled)
            return
        }
        if let unanswered = host.unansweredLaunch, !editing {
            start(unanswered, resent: true)
            return
        }
        guard let directory, images.sendable, let settings = draft.settings else { return }
        let text = prompt.trimmingCharacters(in: .whitespacesAndNewlines)
        // Open at the Mac: it is opened to be read, and nothing is sent to the agent, also if
        // it is free by the time the Mac opens it.
        let mac = conversation.picked?.mac
        let reads = mac?.opens == true
        let request = LaunchRequest(
            agent: agent, candidate: directory, worktree: worktree, prompt: reads ? "" : text, settings: settings,
            resume: conversation.picked?.id, takeOver: takeOver, read: mac?.read == true,
            resumeTitle: conversation.picked?.title, draft: reads ? text : nil)
        guard HostConnection.fits(request) else {
            error = LaunchRefusal.text(HostConnection.CommandFailed(code: "too_large", message: nil), for: .start)
            return
        }
        guard !images.isEmpty, !reads else {
            launch(request)
            return
        }
        // The images first: their ids are part of the request.
        launching = true
        Task {
            do {
                var withImages = request
                // Ids a launch was refused for, also while these upload (a late answer to
                // the earlier request), are uploaded anew.
                images.forgetUploads(Array(host.refusedAttachments))
                withImages.attachments = try await images.upload(to: host).ids
                if !host.refusedAttachments.isDisjoint(with: withImages.attachments) {
                    images.forgetUploads(Array(host.refusedAttachments))
                    withImages.attachments = try await images.upload(to: host).ids
                }
                launching = false
                launch(withImages)
            } catch {
                launching = false
                // The chip says why.
                if !(error is AttachmentTransfer.Failure) { self.error = error.userText }
            }
        }
    }

    /// A new request, as the form has it (its images uploaded): the unanswered one sent
    /// again if it is the same, otherwise given up for this one.
    private func launch(_ request: LaunchRequest) {
        if var unanswered = host.unansweredLaunch, unanswered.request.same(as: request) {
            // Only what stays on this device may have changed.
            unanswered.request.draft = request.draft
            start(unanswered, resent: true)
        } else {
            start(UnansweredLaunch(request: request), resent: false)
        }
    }

    private func start(_ attempt: UnansweredLaunch, resent: Bool) {
        let wasEditing = editing
        editing = false
        if !resent { host.sent(form: attempt.commandID) }
        // Kept until the Mac answers, also if the sheet closes or the app ends meanwhile.
        let previous = host.unansweredLaunch
        host.unansweredLaunch = attempt
        // The next New session for this agent starts from these.
        host.remember(attempt.request.settings, for: attempt.request.agent, path: attempt.request.candidate.path)
        launching = true
        Task { await send(attempt, resent: resent, previous: previous, editing: wasEditing) }
    }

    /// `editing`: the form was a change of `previous`, which it is again if this is never
    /// handed to the channel (so Launch sends the form, not `previous`).
    private func send(
        _ attempt: UnansweredLaunch, resent: Bool, previous: UnansweredLaunch?, editing wasEditing: Bool
    ) async {
        let handed = Flag()
        var sent = false
        // Taken: the sheet closes, and nothing more is sent from it meanwhile.
        defer { if !sent { launching = false } }
        do {
            let id = try await host.launch(
                attempt.request, commandID: attempt.commandID, sentAt: attempt.sentAt, resent: resent,
                images: images, handedOff: { handed.value = true })
            if host.settledLaunch?.commandID == attempt.commandID { host.settledLaunch = nil }
            if host.unansweredLaunch == attempt { host.unansweredLaunch = nil }
            sent = true
            taken = true
            ownTaken = host.isForm(attempt.commandID)
            // Used by the launch: the Mac keeps them, and this device its copies.
            images.removeAll()
            opens(id)
        } catch let failed as HostConnection.CommandFailed {
            // Refused: the Mac keeps that answer for this command id, so a new try is a new one.
            if host.unansweredLaunch == attempt {
                host.unansweredLaunch = nil
                restore(attempt)
            }
            host.settledLaunch = SettledLaunch(
                commandID: attempt.commandID,
                refusal: LaunchRefusal.text(failed, for: attempt.request.resume == nil ? .start : .resume),
                request: attempt.request,
                attachmentsRefused: failed.code == "bad_attachment" ? true : nil)
            if failed.code == "bad_attachment" {
                host.refusedAttachments.formUnion(attempt.request.attachments)
                images.forgetUploads()
            }
            if attempt.request.takeOver != nil || failed.message?.code == "codex_open_in_app" {
                // What has the conversation at the Mac isn't as it was shown.
                let resumed = attempt.request.resume
                await loadHistory(more: false) { $0.id == resumed }
            }
            if failed.code == "not_found" {
                // No longer a candidate, or no such conversation: show the list as it is now.
                conversation.keep(nil)
                pick(nil)
                generation += 1
            }
        } catch {
            // Never given to the channel: a request it replaced is still the one the Mac may
            // have. Once given, it may have gone out.
            if !handed.value, previous != attempt, host.unansweredLaunch == attempt {
                host.unansweredLaunch = previous
                if wasEditing { editing = true }
            }
            // An earlier send's answer may have come meanwhile: it is this one's.
            if let settled = host.settledLaunch, settled.commandID == attempt.commandID {
                show(settled)
            } else {
                self.error = LaunchRefusal.text(error, for: attempt.request.resume == nil ? .start : .resume)
            }
        }
    }

    /// Whether the launch of a late acceptance can be opened: known as a launch or a session.
    var settledOpenable: Bool {
        guard let id = host.settledLaunch?.launch else { return false }
        return host.launches[id] != nil || host.sessions.values.contains { $0.summary.launchID == id }
    }

    /// The answer to a launch whose wait was given up (also while this was closed): a send under
    /// way takes it when it ends. A launch not known here yet (the app restarted, the Mac not
    /// reached) waits until it can be opened.
    func showSettled() {
        guard let settled = host.settledLaunch, !launching, settled.launch == nil || settledOpenable else { return }
        show(settled)
    }

    /// `alert` was read: what it showed is done with.
    func acknowledge(_ alert: Alert) {
        if let command = alert.refusal {
            if host.settledLaunch?.commandID == command { host.settledLaunch = nil }
        } else if error == alert.text {
            error = nil
        }
    }

    /// A late answer to the unanswered launch, as if it came in time.
    private func show(_ settled: SettledLaunch) {
        if let id = settled.launch {
            host.settledLaunch = nil
            if editing {
                // Not to lose what is being written: the launch is listed meanwhile.
                editing = false
                error = String(localized: "The Mac took the earlier request after all; it is listed with the sessions.")
                return
            }
            taken = true
            ownTaken = host.isForm(settled.commandID)
            // Opened to be read: the images written with it, which the Mac wasn't sent, go along
            // (not those of a failed launch being changed here meanwhile).
            if host.conversationRead(id), ownTaken { host.giveDraft("", of: id, images: images) }
            opens(id)
        } else {
            // The refusal shows (the alert) until acknowledged. What is being written stays
            // as it is.
            if !editing, let request = settled.request { restore(UnansweredLaunch(request: request)) }
            // Its images are no longer taken as uploaded, also by a form being changed.
            if settled.attachmentsRefused == true, let ids = settled.request?.attachments { images.forgetUploads(ids) }
            editing = false
            // A copy that couldn't be made: its reason was shown already.
            if settled.refusal == nil { host.settledLaunch = nil }
        }
    }

    // MARK: Closing, and opening again

    /// The sheet closed: by the lock, all of it is kept for the next opening. Whatever it holds,
    /// even emptied: the agent and Worktree chosen are part of it.
    func closed(locked: Bool) {
        host.launchDraft = LaunchForm(
            prompt: prompt, images: images, editing: editing, agent: agent, worktrees: worktrees, settings: settings, conversation: kept
        ).kept(locked: locked, taken: taken)
        guard host.launchDraft == nil else { return }
        host.changed(taken: ownTaken)
        // Given up (Cancel): its own uploads are discarded on the Mac, but not those of
        // the unanswered request, which may still be sent again.
        if !taken { images.clear(keeping: Set(host.unansweredLaunch?.request.attachments ?? [])) }
    }

    /// The past conversation picked, with its directory, or one still kept.
    private var kept: ConversationChoice.Kept? {
        guard let picked = conversation.picked, let directory else { return conversation.kept }
        return .init(agent: agent, candidate: directory, conversation: picked)
    }

    /// The form as the lock closed it, given back once.
    func takeDraft() {
        guard let draft = host.launchDraft else { return }
        host.launchDraft = nil
        // Still changing the request it was changing (the form as saved, nothing put back
        // from the request): if the Mac took that one meanwhile, its answer says so without
        // closing the change. The directory and Worktree are picked again from the list, but
        // for a past conversation's, which is picked with it.
        let given = draft.given(over: LaunchForm(
            prompt: prompt, images: images, editing: editing, agent: agent, worktrees: worktrees, settings: settings, conversation: kept))
        prompt = given.prompt
        images = given.images
        editing = given.editing
        move(to: given.agent)
        worktrees = given.worktrees
        conversation.keep(given.conversation)
        pickKept()
        settings = given.settings
        // The catalogs may have come while the form was closed.
        use(host.models)
    }

    /// Puts a request given up back in the form, to change and send anew: the agent and the
    /// prompt (the directory is picked again from the list as it is now), and the past
    /// conversation it goes on with, with its directory.
    private func restore(_ attempt: UnansweredLaunch) {
        let r = attempt.request
        // Its directory already picked: the toggle shows the request's choice too.
        worktrees[Self.key(r.agent, r.candidate.path)] = r.worktree
        move(to: r.agent)
        settings[r.agent.rawValue] = SettingsDraft(agent: r.agent, settings: r.settings, catalog: host.models[r.agent] ?? [],
                                                   modes: host.permissionModes[r.agent])
        if prompt.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { prompt = r.draft ?? r.prompt }
        // Its images, as uploaded: sent unchanged, the request is still the same one.
        images.keep(r.attachments, from: host.host.id)
        conversation.keep(r.kept)
        pickKept()
    }

    private static func key(_ agent: Agent, _ path: String) -> String { agent.rawValue + "\u{0}" + path }

    /// Set once, from a callback.
    private final class Flag {
        var value = false
    }
}
