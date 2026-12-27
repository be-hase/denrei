import DenreiKit
import Foundation

/// The Resume sheet as it is filled in (docs/spec/07-ios-app.md#resuming): an ended session's
/// conversation, started again from this device as a launch in its directory. The core in Rust has the
/// rules (`daemon/crates/denrei-app/src/resume.rs`). The sheet shows it, and says when to ask the Mac.
@MainActor
@Observable
final class ResumeForm: Identifiable {
    @ObservationIgnored let host: HostConnection
    @ObservationIgnored let session: SessionModel
    /// The Mac took it, as the launch of this id: the sheet closes.
    @ObservationIgnored var opens: (String) -> Void = { _ in }
    @ObservationIgnored private var n: Int64 = 0

    private var settings: SettingsDraft
    var draft: SettingsDraft {
        get { settings }
        set { if newValue != settings { does(CoreCall("settings", with: newValue)) } }
    }
    /// It goes on as it last ran: no settings are offered.
    private(set) var keepsItsSettings = false
    @ObservationIgnored private var openAtMac = false
    /// The Mac has it open, and it can be opened here to be read.
    private(set) var opened: AtMac?
    private var note: Said?
    /// What is to know of the conversation at the Mac before it goes on here.
    var says: String? { note?.text }
    private(set) var ready = false
    private(set) var sending = false
    private var asked: AtMac?
    /// It works at the Mac: what becomes of that is asked.
    var asking: AtMac? {
        get { asked }
        set { if newValue == nil, asked != nil { does(CoreCall("not_taken")) } }
    }
    private var failure: Said?
    var error: String? {
        get { failure?.text }
        set { if newValue == nil, failure != nil { does(CoreCall("read")) } }
    }

    fileprivate init(host: HostConnection, session: SessionModel) {
        self.host = host
        self.session = session
        settings = SettingsDraft(agent: session.summary.agent)
    }

    private func did<Answer: Decodable>(_ what: CoreCall) -> Answer? { host.did(resume: n, what) }
    private func does(_ what: CoreCall) { let _: Nothing? = did(what) }

    fileprivate func open() { does(CoreCall("open", ["s": session.id])) }

    func close() {
        does(CoreCall("close"))
        host.closed(self)
    }

    // MARK: At the Mac

    /// How often it is looked again while something at the Mac has it: it may be done, or start
    /// to work.
    static let every: Duration = .seconds(5)

    /// Looks whether its conversation is open at the Mac, and again while it is: the Claude app
    /// may be done answering, or the terminal closed.
    func followAtMac(every: Duration = every) async {
        while await look(), openAtMac {
            do { try await Task.sleep(for: every) } catch { return }
        }
    }

    /// Nothing changes when the Mac can't tell. False when it can't be asked.
    @discardableResult
    func look() async -> Bool {
        struct At: Decodable { let agent, path: String }
        guard let at: At = did(CoreCall("look")) else { return false }
        var cursor: String?
        var page = 1
        while true {
            guard let result = try? await host.send(.launchHistory(agent: Agent(rawValue: at.agent), path: at.path, cursor: cursor))
            else { return true }
            // Its titles are for the sessions, also when no sheet (none is 0) wants the rest any more.
            let next: String? = host.did(resume: Task.isCancelled ? 0 : n, CoreCall("listed", [
                "agent": at.agent, "page": page, "cursor": cursor, "data": resultData(result.data),
            ]))
            guard let next else { return true }
            cursor = next
            page += 1
        }
    }

    // MARK: Resuming

    private struct Started: Decodable {
        let request: LaunchRequest
        /// What of its settings isn't the Mac's default; nil when none were offered.
        let own: LaunchSettings?
        let command: String
    }

    /// `takeOver`: chosen for what `asking` says.
    func start(taking takeOver: TakeOver? = nil) {
        guard let said: Started = did(CoreCall("start", ["take_over": takeOver])) else { return }
        if let own = said.own { LaunchSettings.remember(own, for: said.request.agent) }
        Task {
            do {
                let id = try await host.launch(said.request, commandID: said.command)
                does(CoreCall("taken"))
                opens(id)
            } catch {
                // What has it at the Mac may have changed.
                await look()
                does(CoreCall("failed", [
                    "refused": error is HostConnection.CommandFailed, "why": LaunchRefusal.text(error, for: .resume),
                ]))
            }
        }
    }

    // MARK: What the core says

    struct Changes: Decodable {
        fileprivate let n: Int64
        fileprivate let set: CoreSet<ResumeForm>?
    }

    func take(_ changes: Changes) {
        if n == 0 { n = changes.n }
        if n == changes.n { changes.set?.apply(to: self) }
    }
}

extension ResumeForm: CoreMirror {
    static func setter(_ name: CoreObject.Name, _ fields: CoreObject) throws -> Setter? {
        switch name.stringValue {
        case "draft": try set(\.settings, name, fields)
        case "keeps_settings": try set(\.keepsItsSettings, name, fields)
        case "open_at_mac": try set(\.openAtMac, name, fields)
        case "opened": try set(\.opened, name, fields)
        case "says": try set(\.note, name, fields)
        case "ready": try set(\.ready, name, fields)
        case "sending": try set(\.sending, name, fields)
        case "asking": try set(\.asked, name, fields)
        case "error": try set(\.failure, name, fields)
        // Its session, which it was made for.
        case "s": { _ in }
        default: nil
        }
    }
}

extension HostConnection {
    /// Opens the Resume sheet for `session`.
    func resuming(_ session: SessionModel) -> ResumeForm {
        let new = ResumeForm(host: self, session: session)
        resume = new
        new.open()
        return new
    }
}
