@testable import DenreiKit
import Foundation
import Testing
@testable import Denrei

/// Going on in a copy of a Codex conversation another Codex has open, and what is written
/// meanwhile, which is never lost.
@MainActor
struct CopyTests {
    private let original = "codex:019b2c4d-0000-7000-8000-000000000002"
    private let copy = "codex:019b2c4d-0000-7000-8000-000000000003"

    private func summary(_ id: String, mac: String? = nil, rc: Bool = true) -> String {
        let mac = mac.map { #","mac":\#($0)"# } ?? ""
        return #"{"id":"\#(id)","agent":"codex","cwd":"/w/app","surface":"launched","rc":\#(rc),"status":"active","turn":"idle","synced":true,"last_seq":1,"title":"Fix the build","launch":{"id":"k1","settings":{"model":"m","mode":"manual"}\#(mac)}}"#
    }

    private let app = #"{"place":"codex_app","state":"idle","app":"ChatGPT","copy":true}"#

    /// A Mac with the original's session, and what it was asked to launch.
    private final class Asked { var ops: [Command.Op] = [] }

    private func connection(_ hosts: FakeHosts, refuses: String? = nil, copies: Bool = true) -> (HostConnection, Asked) {
        let host = hosts.connection
        host.demo([Data(#"{"t":"welcome","clock":1,"sessions":[\#(summary(original, mac: app))],"host":{"name":"mac"}}"#.utf8),
                   Data(#"{"t":"caught_up"}"#.utf8)], path: .local)
        let asked = Asked()
        host.demoAnswer = { op in
            switch op {
            case .launchModels:
                return Self.result(#"{"t":"result","ok":true,"data":{"models":[],"resume":true,"copy":\#(copies)}}"#)
            case .launchStart:
                asked.ops.append(op)
                return Self.result(refuses ?? #"{"t":"result","ok":true,"data":{"launch":"k2"}}"#)
            default: return nil
            }
        }
        return (host, asked)
    }

    private static func result(_ json: String) -> CommandResult? {
        try? JSONDecoder().decode(CommandResult.self, from: Data(json.utf8))
    }

    private func launch(_ state: String, _ more: String = "") -> Data {
        Data(#"{"t":"event","s":"","seq":9,"at":9,"kind":"launch.updated","launch":"k2","agent":"codex","path":"/w/app","worktree":false,"state":"\#(state)","device":"d"\#(more)}"#.utf8)
    }

    @Test func aSessionAnotherCodexHasSaysSo() throws {
        let hosts = FakeHosts()
        let (host, _) = connection(hosts)
        let session = try #require(host.sessions[original])
        #expect(session.elsewhere?.app == "ChatGPT" && !session.openAtMac)
        #expect(AtMac.label(session.elsewhere) == String(localized: "Open in the \("ChatGPT") App"))
        // Free again, or ended.
        host.demo([Data(#"{"t":"event","s":"\#(original)","seq":2,"at":2,"kind":"session.updated",\#(summary(original).dropFirst())"#.utf8)], path: .local)
        #expect(session.elsewhere == nil)
        // One an app that knows no copies is told of isn't offered one.
        host.demo([Data(#"{"t":"event","s":"\#(original)","seq":3,"at":3,"kind":"session.updated",\#(summary(original, mac: #"{"place":"terminal","state":"idle"}"#).dropFirst())"#.utf8)], path: .local)
        #expect(session.elsewhere == nil)
    }

    @Test func whatIsWrittenGoesWithTheCopy() async throws {
        let hosts = FakeHosts()
        let (host, asked) = connection(hosts)
        let session = try #require(host.sessions[original])
        session.draft = "now the changelog "
        await host.continueInCopy(session)
        guard case let .launchStart(agent, path, worktree, prompt, _, settings, resume, _, copies, _)? = asked.ops.first else {
            Issue.record("not a launch.start"); return
        }
        #expect(agent == .codex && path == "/w/app" && !worktree && prompt == "now the changelog" && copies)
        #expect(settings == LaunchSettings(model: "m", mode: "manual"))
        #expect(resume == String(original.dropFirst(6)))
        // It stays in the composer until the copy is there.
        #expect(session.startingCopy && session.draft == "now the changelog " && session.copiedTo == nil)
        host.demo([launch("bound", #","session":"\#(copy)""#)], path: .local)
        #expect(!session.startingCopy && session.draft.isEmpty && session.copiedTo == "k2")
    }

    @Test func whatIsWrittenStaysWhenTheCopyCantBeMade() async throws {
        let hosts = FakeHosts()
        let (host, asked) = connection(hosts)
        let session = try #require(host.sessions[original])
        session.draft = "now the changelog"
        await host.continueInCopy(session)
        host.demo([launch("failed", #","reason":"no","detail":{"code":"copy_nothing_yet"}"#)], path: .local)
        #expect(!session.startingCopy && session.draft == "now the changelog" && session.copiedTo == nil)
        #expect(session.copyError?.contains("first turn") == true)
        // Asked again, it is another request, not the one that has its answer.
        host.demoAnswer = { op in
            if case .launchStart = op { asked.ops.append(op) }
            return Self.result(#"{"t":"result","ok":true,"data":{"launch":"k3","resume":true,"copy":true}}"#)
        }
        await host.continueInCopy(session)
        #expect(asked.ops.count == 2 && session.startingCopy)
        // New Session has a form to begin from, for one sent from there.
        #expect(host.failedRequest("k3") == nil)
        #expect(host.failedRequest("k2")?.prompt == "now the changelog")
    }

    @Test func aRefusedCopyKeepsWhatIsWritten() async throws {
        let hosts = FakeHosts()
        let (host, _) = connection(
            hosts, refuses: #"{"t":"result","ok":false,"code":"limit","message":"5 sessions run","detail":{"code":"launches_full","running":5}}"#)
        let session = try #require(host.sessions[original])
        session.draft = "now the changelog"
        await host.continueInCopy(session)
        #expect(!session.startingCopy && session.copyError != nil && session.draft == "now the changelog")
    }

    @Test func anInstructionAnotherCodexKeptOutComesBackToTheComposer() throws {
        let hosts = FakeHosts()
        let (host, _) = connection(hosts)
        let session = try #require(host.sessions[original])
        func discarded(_ command: String, _ seq: Int) -> Data {
            Data(#"{"t":"event","s":"\#(original)","seq":\#(seq),"at":\#(seq),"kind":"prompt.state","command_id":"\#(command)","state":"discarded","reason":"open","detail":{"code":"codex_open_in_app"}}"#.utf8)
        }
        let sent = session.promptAttempt(text: "go on", attachments: [])
        session.promptHanded(sent)
        session.promptSettled(sent)
        host.demo([discarded(sent.commandID, 5)], path: .local)
        // In the composer, and no row or notice repeats what the card says.
        #expect(session.draft == "go on" && session.items.isEmpty && session.pending.isEmpty)
        // One sent with a launch that resumed it.
        session.draft = ""
        let dir = LaunchCandidate(name: "app", path: "/w/app", lastUsed: 0, git: true)
        host.keep(LaunchRequest(agent: .codex, candidate: dir, worktree: false, prompt: "and the tests", resume: "x"),
                  of: "k7", commandID: "c7")
        host.demo([discarded("c7", 6)], path: .local)
        #expect(session.draft == "and the tests")
        // Another device's is told.
        session.draft = ""
        host.demo([discarded("theirs", 7)], path: .local)
        #expect(session.draft.isEmpty && session.items.count == 1)
    }

    @Test func anArchivedSessionSaysSo() throws {
        let hosts = FakeHosts()
        let (host, _) = connection(hosts)
        let session = try #require(host.sessions[original])
        #expect(!session.archived)
        let archived = summary(original).replacingOccurrences(of: #""launch":{"#, with: #""launch":{"archived":true,"#)
        host.demo([Data(#"{"t":"event","s":"\#(original)","seq":2,"at":2,"kind":"session.updated",\#(archived.dropFirst())"#.utf8)], path: .local)
        #expect(session.archived && session.elsewhere == nil)
        // One sent just before comes back.
        let sent = session.promptAttempt(text: "go on", attachments: [])
        session.promptHanded(sent)
        session.promptSettled(sent)
        host.demo([Data(#"{"t":"event","s":"\#(original)","seq":3,"at":3,"kind":"prompt.state","command_id":"\#(sent.commandID)","state":"discarded","reason":"r","detail":{"code":"codex_archived"}}"#.utf8)], path: .local)
        #expect(session.draft == "go on" && session.items.isEmpty)
    }

    @Test func imagesComeBackToTheComposerWithTheirInstruction() throws {
        let hosts = FakeHosts()
        let (host, _) = connection(hosts)
        let session = try #require(host.sessions[original])
        func discarded(_ command: String, _ seq: Int) -> Data {
            Data(#"{"t":"event","s":"\#(original)","seq":\#(seq),"at":\#(seq),"kind":"prompt.state","command_id":"\#(command)","state":"discarded","reason":"open","detail":{"code":"codex_open_in_app"}}"#.utf8)
        }
        // Its answer is in: the composer is empty.
        let sent = session.promptAttempt(text: "like this", attachments: ["img1", "img2"])
        session.promptHanded(sent)
        session.promptSettled(sent)
        host.demo([discarded(sent.commandID, 5)], path: .local)
        #expect(session.draft == "like this" && session.images.chips.count == 2)
        #expect(session.imagesBack(sent.commandID) && session.items.isEmpty && session.pending.isEmpty)
        // They are uploaded anew: the Mac took those uploads with the instruction.
        #expect(session.images.chips.allSatisfy { $0.uploadedID == nil })
        // Before its answer: those in the composer stay, and aren't doubled.
        session.draft = ""
        session.images.removeAll()
        session.images.keep(["img3"], from: host.host.id)
        let early = session.promptAttempt(text: "", attachments: ["img3"])
        session.promptHanded(early)
        host.demo([discarded(early.commandID, 6)], path: .local)
        #expect(session.images.chips.count == 1 && session.imagesBack(early.commandID) && session.draft.isEmpty)
        // No room for them: its row stays, and says so.
        session.images.removeAll()
        let most = AttachmentTransfer.maxPerMessage
        session.images.keep((0..<most).map { "other\($0)" }, from: host.host.id)
        let full = session.promptAttempt(text: "and this", attachments: ["img4"])
        session.promptHanded(full)
        host.demo([discarded(full.commandID, 7)], path: .local)
        #expect(session.images.chips.count == most && !session.imagesBack(full.commandID))
        #expect(session.items.count == 1 && session.draft.isEmpty)
    }

    @Test func whatWasWrittenForAConversationOpenedToBeReadGoesToItsComposer() async throws {
        let hosts = FakeHosts()
        let (host, asked) = connection(hosts)
        let dir = LaunchCandidate(name: "app", path: "/w/app", lastUsed: 0, git: true)
        let request = LaunchRequest(agent: .codex, candidate: dir, worktree: false, prompt: "", resume: "r", draft: "and the docs")
        let stored = try JSONDecoder().decode(LaunchRequest.self, from: JSONEncoder().encode(request))
        #expect(stored == request && stored.kept?.conversation.mac?.copy == true)
        let images = ImageDraft()
        images.keep(["img1"], from: host.host.id)
        _ = try await host.launch(request, images: images)
        // The Mac is sent nothing of it.
        guard case let .launchStart(_, _, _, prompt, attachments, _, resume, _, copies, _)? = asked.ops.first else {
            Issue.record("not a launch.start"); return
        }
        #expect(prompt == nil && attachments.isEmpty && resume == "r" && !copies && images.isEmpty)
        // Its session is new here, and comes after the launch is bound.
        let read = "codex:019b2c4d-0000-7000-8000-000000000009"
        host.demo([launch("bound", #","session":"\#(read)""#)], path: .local)
        #expect(host.sessions[read] == nil)
        host.demo([Data(#"{"t":"event","s":"\#(read)","seq":2,"at":2,"kind":"session.updated",\#(summary(read, mac: app).dropFirst())"#.utf8)], path: .local)
        let session = try #require(host.sessions[read])
        #expect(session.draft == "and the docs" && session.images.chips.map(\.uploadedID) == ["img1"])
        // Once.
        session.draft = ""
        host.demo([launch("bound", #","session":"\#(read)""#)], path: .local)
        #expect(session.draft.isEmpty && session.images.chips.count == 1)
        // Its answer was lost, and the launch's own update tells: the text goes along, and only once.
        host.unansweredLaunch = UnansweredLaunch(request: request, commandID: "c9")
        host.demo([Data(#"{"t":"event","s":"","seq":10,"at":10,"kind":"launch.updated","launch":"k9","agent":"codex","path":"/w/app","worktree":false,"state":"bound","device":"d","command_id":"c9","session":"\#(read)"}"#.utf8)], path: .local)
        #expect(session.draft == "and the docs" && host.unansweredLaunch == nil)
        session.draft = ""
        host.giveDraft("and the docs", of: "k9")
        #expect(session.draft.isEmpty)
    }

    /// A launch that failed gives back what was written with it, images included.
    @Test func whatWasWrittenForALaunchThatFailedCanBeSentAgain() async throws {
        let hosts = FakeHosts()
        let (host, _) = connection(hosts)
        let dir = LaunchCandidate(name: "app", path: "/w/app", lastUsed: 0, git: true)
        _ = try await host.launch(LaunchRequest(agent: .codex, candidate: dir, worktree: false, prompt: "a long one"))
        #expect(host.failedRequest("k2") == nil, "it is still starting")
        host.demo([launch("failed", #","reason":"no""#)], path: .local)
        #expect(host.failedRequest("k2")?.prompt == "a long one")
        host.change(failed: "k2")
        #expect(host.changeRequest && host.settledLaunch?.request?.prompt == "a long one")
        // Nothing was written: nothing to give back.
        let bare = FakeHosts()
        let (other, _) = connection(bare)
        _ = try await other.launch(LaunchRequest(agent: .codex, candidate: dir, worktree: false, prompt: ""))
        other.demo([launch("failed", #","reason":"no""#)], path: .local)
        #expect(other.failedRequest("k2") == nil)
        // To be read: its images never left the device.
        let read = FakeHosts()
        let (third, _) = connection(read)
        let images = ImageDraft()
        images.keep(["img1"], from: third.host.id)
        _ = try await third.launch(
            LaunchRequest(agent: .codex, candidate: dir, worktree: false, prompt: "", resume: "r", draft: "and this"), images: images)
        third.demo([launch("failed", #","reason":"no""#)], path: .local)
        third.change(failed: "k2")
        #expect(third.settledLaunch?.request?.draft == "and this")
        #expect(third.launchDraft?.images.chips.map(\.uploadedID) == ["img1"])
        // Asked for again with the form still there: once.
        third.change(failed: "k2")
        #expect(third.launchDraft?.images.chips.count == 1)
        // The form is given up: they are still there for the next try.
        third.launchDraft?.images.clear()
        third.launchDraft = nil
        third.changed(taken: false)
        #expect(third.failedRequest("k2") != nil)
        third.change(failed: "k2")
        #expect(third.launchDraft?.images.chips.count == 1)
        // An earlier launch the Mac takes meanwhile isn't what the form has; the one sent from it is.
        #expect(!third.isForm("earlier"))
        third.sent(form: "changed")
        #expect(third.isForm("changed"))
        // The Mac took the changed one: they went with it.
        third.launchDraft = nil
        third.changed(taken: true)
        third.change(failed: "k2")
        #expect(third.launchDraft == nil)
    }

    /// The composer it goes to has as many images as an instruction takes already: all are kept,
    /// and nothing is sent until some are removed.
    @Test func imagesHandedToAFullComposerAreKept() async throws {
        let hosts = FakeHosts()
        let (host, _) = connection(hosts)
        let session = try #require(host.sessions[original])
        let most = AttachmentTransfer.maxPerMessage
        session.images.keep((0..<most).map { "old\($0)" }, from: host.host.id)
        #expect(session.images.sendable && !session.images.tooMany)
        let dir = LaunchCandidate(name: "app", path: "/w/app", lastUsed: 0, git: true)
        let images = ImageDraft()
        images.keep(["new"], from: host.host.id)
        _ = try await host.launch(
            LaunchRequest(agent: .codex, candidate: dir, worktree: false, prompt: "", resume: "r", draft: "and this"), images: images)
        host.demo([launch("bound", #","session":"\#(original)""#)], path: .local)
        #expect(session.draft == "and this" && images.isEmpty)
        #expect(session.images.chips.count == most + 1 && session.images.chips.last?.uploadedID == "new")
        #expect(session.images.tooMany && !session.images.sendable)
        session.images.remove(try #require(session.images.chips.first))
        #expect(session.images.sendable)
    }

    @Test func aPastConversationAnotherCodexHasGoesOnInACopy() throws {
        let page = PastConversations(data: .object(["conversations": .array([
            .object(["id": .string("a"), "running": .bool(true), "at_mac": .bool(true),
                     "mac": .object(["place": .string("codex"), "state": .string("busy"), "copy": .bool(true)])]),
        ])]))
        let past = try #require(page.conversations.first)
        #expect(past.available)
        #expect(AtMac.label(past.mac) == String(localized: "Working in Another Codex"))
        let dir = LaunchCandidate(name: "app", path: "/w/app", lastUsed: 0, git: true)
        let request = LaunchRequest(agent: .codex, candidate: dir, worktree: false, prompt: "go", resume: "a", copy: true)
        // Kept across a restart of the app, to be sent again as it was.
        let kept = try JSONDecoder().decode(LaunchRequest.self, from: JSONEncoder().encode(request))
        #expect(kept.copy && kept.same(as: request))
        var resume = request
        resume.copy = false
        #expect(!resume.same(as: request))
        // A new conversation is no copy.
        #expect(!LaunchRequest(agent: .codex, candidate: dir, worktree: false, prompt: "go", copy: true).copy)
    }

    @Test func aMacThatKnowsNoCopiesIsntAskedForOne() async throws {
        let hosts = FakeHosts()
        // It would take it for a resume of the original.
        let (host, asked) = connection(hosts, copies: false)
        let session = try #require(host.sessions[original])
        session.draft = "go on"
        await host.continueInCopy(session)
        #expect(asked.ops.isEmpty && session.draft == "go on" && session.copyError != nil && !session.startingCopy)
    }

    @Test func aCopyWhoseAnswerWasLostIsTheSessionsStill() throws {
        let hosts = FakeHosts()
        let (host, _) = connection(hosts)
        let session = try #require(host.sessions[original])
        session.draft = "go on"
        session.copySent(.init(commandID: "c1", draft: "go on", images: nil))
        host.demo([launch("starting", #","command_id":"other""#)], path: .local)
        #expect(!session.startingCopy)
        host.demo([Data(#"{"t":"event","s":"","seq":10,"at":9,"kind":"launch.updated","launch":"k8","agent":"codex","path":"/w/app","worktree":false,"state":"starting","device":"d","command_id":"c1"}"#.utf8)], path: .local)
        #expect(session.startingCopy, "it can't be asked for twice")
        host.demo([Data(#"{"t":"event","s":"","seq":11,"at":9,"kind":"launch.updated","launch":"k8","agent":"codex","path":"/w/app","worktree":false,"state":"bound","device":"d","command_id":"c1","session":"\#(copy)"}"#.utf8)], path: .local)
        #expect(session.draft.isEmpty && session.copiedTo == "k8" && !session.startingCopy)
    }

    @Test func aFailedCopyIsAskedForAnew() throws {
        let model = try #require({ () -> SessionModel? in
            let (host, _) = connection(FakeHosts())
            return host.sessions[original]
        }())
        let dir = LaunchCandidate(name: "app", path: "/w/app", lastUsed: 0, git: true)
        let request = LaunchRequest(agent: .codex, candidate: dir, worktree: false, prompt: "go", resume: "a", copy: true)
        let first = model.copyAttempts.commandID(for: request)
        #expect(model.copyAttempts.commandID(for: request) == first, "with no answer, it is the same command")
        model.notCopied("no")
        #expect(model.copyAttempts.commandID(for: request) != first)
        // Put back in the form, it is a copy still.
        #expect(request.kept?.conversation.mac?.copy == true)
    }

    @Test func aFirstInstructionTheCopyDidntTakeShowsWhatItSaid() throws {
        let hosts = FakeHosts()
        let (host, _) = connection(hosts)
        let session = try #require(host.sessions[original])
        let dir = LaunchCandidate(name: "app", path: "/w/app", lastUsed: 0, git: true)
        host.keep(LaunchRequest(agent: .codex, candidate: dir, worktree: false, prompt: "and the tests", resume: "x", copy: true),
                  of: "k7", commandID: "c7")
        host.demo([Data(#"{"t":"event","s":"\#(original)","seq":6,"at":6,"kind":"prompt.state","command_id":"c7","state":"discarded","reason":"Codex didn't start the turn (no such model)"}"#.utf8)], path: .local)
        guard case let .user(text, _, _)? = session.items.last?.kind else { Issue.record("no row"); return }
        #expect(text == "and the tests" && session.failures["c7"] != nil && session.draft.isEmpty)
    }
}
