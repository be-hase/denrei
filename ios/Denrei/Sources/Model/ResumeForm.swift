import DenreiKit
import Foundation

/// The Resume sheet as it is filled in (docs/spec/07-ios-app.md#resuming): an ended session's
/// conversation, started again from this device as a launch in its directory. The sheet shows it,
/// and says when to ask the Mac.
@MainActor
@Observable
final class ResumeForm {
    /// What is to know of the conversation at the Mac before it goes on here.
    enum Note: Equatable {
        /// It can be opened to be read.
        case read(AtMac)
        case said(String)
    }

    let host: HostConnection
    let session: SessionModel
    /// The Mac took it, as the launch of this id: the sheet closes.
    @ObservationIgnored var opens: (String) -> Void = { _ in }

    var draft: SettingsDraft
    private(set) var sending = false
    var error: String?
    /// It works at the Mac: what becomes of that is asked.
    var asking: AtMac?
    /// The command id of the request last sent, kept while it has no answer.
    private var attempts = ResumeAttempts()
    /// What has its conversation at the Mac, as the directory's past conversations say.
    private let hold = ResumeHold()

    init(host: HostConnection, session: SessionModel) {
        self.host = host
        self.session = session
        draft = session.resumeSettings(in: host)
    }

    /// Takes what the Mac has said by now of what the agent takes, and runs with.
    func use() {
        let agent = session.summary.agent
        draft.use(host.models[agent] ?? [])
        draft.listedModes = host.permissionModes[agent] ?? draft.listedModes
        draft.use(defaultsOf: host, path: session.summary.cwd)
    }

    /// A Claude Code session launched from a device by a Mac that ran it as a background
    /// session (one that doesn't say where its conversations are): those go on as they last
    /// ran, so no settings are offered. The Mac's denrei takes the settings given.
    var keepsItsSettings: Bool {
        session.summary.agent == .claude && session.summary.surface == .launched && session.held == nil
    }

    /// Open at the Mac, as the session's summary says while the Mac lists it, or as the
    /// directory's past conversations did.
    private var openAtMac: Bool {
        hold.atMac || (session.held == .mac && session.maybeOpenAtMac)
    }

    private var mac: AtMac? { hold.atMac ? hold.mac : openAtMac ? session.atMac : nil }

    /// The Mac has it open, and it can be opened here to be read.
    var opened: AtMac? { mac.flatMap { $0.opens ? $0 : nil } }

    var note: Note? {
        if let opened { return .read(opened) }
        if openAtMac {
            return .said(
                mac?.hold != nil
                    ? String(localized: "This conversation is open at the Mac. Resuming it here closes it in the terminal there. Anything typed there but not sent is lost.")
                    : mac?.place == .claudeApp
                    ? String(localized: "The Claude app at the Mac works in this conversation. Resume it here once that is done.")
                    : String(localized: "This conversation is open at the Mac. Close it there to resume it here."))
        }
        guard session.maybeOpenAtMac, !hold.known else { return nil }
        return .said(String(localized: "If this session is still open at the Mac, close it there first."))
    }

    var ready: Bool {
        (keepsItsSettings || draft.settings != nil) && host.state == .online && (!openAtMac || mac?.hold != nil || opened != nil)
    }

    // MARK: At the Mac

    /// What `hold` looks for, and how.
    private var asked: (id: String, page: (String?) async throws -> PastConversations)? {
        let s = session.summary
        guard host.state == .online, host.resumeAgents.contains(s.agent),
              let id = session.conversationID else { return nil }
        return (id, { [host] in try await host.history(agent: s.agent, path: s.cwd, cursor: $0) })
    }

    /// Looks whether its conversation is open at the Mac, and again while it is: the Claude app
    /// may be done answering, or the terminal closed.
    func followAtMac() async {
        guard let asked else { return }
        await hold.follow(asked.id, while: { openAtMac }, ask: asked.page)
    }

    func checkAtMac() async {
        guard let asked else { return }
        await hold.look(for: asked.id, ask: asked.page)
    }

    // MARK: Resuming

    func start() {
        guard openAtMac, let mac, let hold = mac.hold else { return start(taking: nil) }
        if mac.state == .idle { start(taking: TakeOver(hold: hold)) } else { asking = mac }
    }

    func start(taking takeOver: TakeOver?) {
        guard !sending, let settings = keepsItsSettings ? session.summary.launchSettings : draft.settings,
              let request = session.resumeRequest(settings: settings, takeOver: takeOver, read: opened?.read == true)
        else { return }
        let commandID = attempts.commandID(for: request)
        if !keepsItsSettings { host.remember(settings, for: request.agent, path: request.candidate.path) }
        sending = true
        Task {
            defer { sending = false }
            do {
                opens(try await host.launch(request, commandID: commandID))
            } catch {
                attempts.failed(error)
                // What has it at the Mac may have changed.
                await checkAtMac()
                self.error = LaunchRefusal.text(error, for: .resume)
            }
        }
    }
}
