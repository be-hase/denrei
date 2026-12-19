import CryptoKit
import Foundation
import Synchronization
import Testing

@testable import DenreiKit

@Suite struct NotificationTests {
    let device = SoftwareDeviceKeys()
    let hostSign = P256.Signing.PrivateKey()
    let hostBox = P256.KeyAgreement.PrivateKey()
    let now: UInt64 = 1_765_700_000
    let dir = FileManager.default.temporaryDirectory.appending(path: "denrei-notify-\(UUID().uuidString)")

    var nowMS: Int64 { Int64(now) * 1000 }

    func pairedHost() throws -> PairedHost {
        var host = PairedHost(key: hostSign.publicKey, name: "mac", boxKey: hostBox.publicKey, discoveryKey: nil, enrollment: 1_765_600_000_000)
        let b = binding(owner: hostSign.publicKey, app: "mac", topic: "com.example.denrei.mac", issued: now)
        let a = try Address.issue(
            owner: hostSign, binding: b, sender: device.signing.publicKey, purpose: .peer, gen: 2, expires: now + 86_400)
        _ = host.update(hostPush: a, device: device.signing.publicKey, now: now)
        return host
    }

    var hostID: KeyID { KeyID(publicKey: hostSign.publicKey) }

    static let rules = #"[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ls"}],"behavior":"allow","destination":"session"}]"#

    func approvalEvent(
        input: String = #"{"command":"ls"}"#, digest: String? = "ZGlnZXN0", displayable: Bool = true,
        rules: String? = Self.rules, diffPartial: Bool = false
    ) -> String {
        let d = digest.map { #","digest":"\#($0)""# } ?? ""
        let r = rules.map { #","session_rules":\#($0)"# } ?? ""
        let p = diffPartial ? #","diff":"@@ -1 +1 @@","diff_partial":true"# : ""
        return #"{"s":"claude:1","seq":812,"at":1765700000123,"kind":"approval.requested","n":4,"tool":"Bash","summary":"ls","input":\#(input),"command":"ls","cwd":"/work/my-repo","options":["allow","allow_session","deny"],"wait_until":\#(nowMS + 60_000),"displayable":\#(displayable)\#(d)\#(r)\#(p)}"#
    }

    func alert(
        kind: String = "approval", event: String? = nil, complete: Bool = true, level: String = "time-sensitive",
        running: Bool = true, agent: String = "claude", session: String = "claude:1", id: Data = Data(repeating: 7, count: 16),
        body: String = "Bash: ls", extra: String = ""
    ) -> Data {
        let e = (event.map { #","event":\#($0)"# } ?? "") + extra
        return Data(#"{"t":"alert","id":"\#(Base64URL.encode(id))","kind":"\#(kind)","s":"\#(session)","agent":"\#(agent)","label":"Session 1","dir":"my-repo","level":"\#(level)","title":"Claude · my-repo needs approval","body":"\#(body)"\#(e),"complete":\#(complete),"epoch":3,"gen":12,"running":\#(running)}"#.utf8)
    }

    func push(_ message: Data, from host: PairedHost? = nil) throws -> [AnyHashable: Any] {
        let sealed = try Sealed.seal(
            .push, hostID: hostID, deviceID: device.deviceKeys.id, signer: hostSign, recipient: device.box.publicKey,
            payload: message)
        return ["aps": ["alert": ["title": "denrei", "loc-key": "New activity"]],
                "denrei": ["v": 1, "f": hostID.text, "s": Base64URL.encode(sealed)]]
    }

    func receiver(openApp: Bool = false) throws -> AlertReceiver {
        AlertReceiver(
            hosts: [try pairedHost()], deviceID: device.deviceKeys.id, box: device.box,
            records: AlertRecords(directory: dir.appending(path: "alerts")),
            seen: SeenAlerts(url: dir.appending(path: "alerts-seen.json")), approvalsOpenApp: openApp)
    }

    // MARK: Reading and showing alerts

    @Test func aCompleteApprovalOffersItsActionsAndKeepsARecord() throws {
        let r = try receiver()
        let userInfo = try push(alert(event: approvalEvent()))
        guard case .alert(let p, let key) = r.receive(userInfo, now: now) else {
            Issue.record("not shown as an alert")
            return
        }
        #expect(p.title == "Claude · my-repo needs approval" && p.body == "Bash: ls")
        #expect(p.category == AlertCategory.approval && p.level == .timeSensitive && p.sound)
        #expect(p.thread == AlertPlan.thread(host: hostID, session: "claude:1") && p.thread?.count == 26)
        #expect(key == AlertRecords.key(userInfo: userInfo))
        let record = try #require(r.records.get(key))
        #expect(record.approval?.n == 4 && record.approval?.digest == "ZGlnZXN0" && record.approval?.complete == true)
        #expect(record.approval?.input == .object(["command": .string("ls")]))
        #expect(record.approval?.cwd == "/work/my-repo")
        #expect(record.approval?.hasSessionRules == true)
        #expect(AlertAction.offered(for: record, approvalsOpenApp: false, nowMS: nowMS) == [.allow, .allowSession, .deny])
        #expect(record.host == hostID.text && record.session == "claude:1")
        #expect(record.isShown(title: p.title, subtitle: "", body: p.body))
    }

    @Test(arguments: [
        (false, true, true, false),  // shortened: not complete
        (true, false, true, false),  // not displayable
        (true, true, false, false),  // no digest
        (true, true, true, true),  // answered in the app
    ])
    func anApprovalThatCantBeAllowedHereOnlyOpens(complete: Bool, displayable: Bool, digest: Bool, openApp: Bool) throws {
        let r = try receiver(openApp: openApp)
        let event = approvalEvent(digest: digest ? "ZGlnZXN0" : nil, displayable: displayable)
        guard case .alert(let p, _) = r.receive(try push(alert(event: event, complete: complete)), now: now) else {
            Issue.record("not shown as an alert")
            return
        }
        #expect(p.category == AlertCategory.approvalOpen)
        #expect(p.record?.approval?.complete != true || openApp)
        // Deny (when there is a record to bind it to) and Open; with Face ID for approvals, Open.
        let offered = AlertAction.offered(for: p.record, approvalsOpenApp: openApp, nowMS: nowMS)
        #expect(offered == (openApp || p.record == nil ? [.open] : [.deny, .open]))
    }

    @Test func anApprovalAlertedAgainReplacesTheFirstQuietly() throws {
        // Sent again after an unknown delivery: another id, the same request.
        let r = try receiver()
        guard case .alert(let first, _) = r.receive(try push(alert(event: approvalEvent())), now: now),
              case .alert(let again, let key) = r.receive(
                  try push(alert(event: approvalEvent(), id: Data(repeating: 9, count: 16))), now: now + 5)
        else {
            Issue.record("not shown as alerts")
            return
        }
        #expect(first.sound && first.level == .timeSensitive)
        #expect(!again.sound && again.level == .passive && again.category == AlertCategory.approval)
        #expect(r.records.get(key)?.approval?.n == 4)
        // Another request alerts as usual.
        let other = approvalEvent().replacingOccurrences(of: #""n":4"#, with: #""n":5"#)
        guard case .alert(let next, _) = r.receive(
            try push(alert(event: other, id: Data(repeating: 10, count: 16))), now: now + 6)
        else {
            Issue.record("not shown as an alert")
            return
        }
        #expect(next.sound && next.level == .timeSensitive)
    }

    @Test func anAlertDeliveredLateLeavesTheLaterOneShown() throws {
        let r = try receiver()
        func resolved(_ seq: Int, _ decision: String) -> String {
            #"{"s":"claude:1","seq":\#(seq),"at":1765700000200,"kind":"approval.resolved","n":4,"decision":"\#(decision)"}"#
        }
        func receive(_ message: Data) throws -> AlertPresentation? {
            guard case .alert(let p, _) = r.receive(try push(message), now: now) else { return nil }
            return p
        }
        _ = try receive(alert(event: approvalEvent()))
        let allowed = try receive(alert(kind: "approval.resolved", event: resolved(813, "allow"), level: "passive",
                                        id: Data(repeating: 1, count: 16), body: "Allowed from iPhone"))
        #expect(allowed?.body == "Allowed from iPhone")
        // The correction, then the earlier withdrawal and the approval again, late.
        let expired = try receive(alert(kind: "approval.resolved", event: resolved(814, "expired"), level: "passive",
                                        id: Data(repeating: 2, count: 16), body: "No longer waiting"))
        #expect(expired?.body == "No longer waiting")
        for (id, message) in [
            (3, alert(kind: "approval.resolved", event: resolved(813, "allow"), level: "passive",
                      id: Data(repeating: 3, count: 16), body: "Allowed from iPhone")),
            (4, alert(event: approvalEvent(), id: Data(repeating: 4, count: 16))),
        ] {
            let late = try receive(message)
            #expect(late?.body == "No longer waiting", "\(id)")
            #expect(late?.category == nil && late?.record == nil && late?.level == .passive && late?.sound == false)
        }
    }

    @Test func aLateWithdrawalLeavesANewerApprovalActionable() throws {
        let r = try receiver()
        let newer = approvalEvent().replacingOccurrences(of: #""n":4"#, with: #""n":5"#)
            .replacingOccurrences(of: #""seq":812"#, with: #""seq":900"#)
        guard case .alert(let shown, _) = r.receive(try push(alert(event: newer, body: "Bash: make")), now: now),
              case .alert(let late, let key) = r.receive(
                  try push(alert(kind: "approval.resolved",
                                 event: #"{"s":"claude:1","seq":813,"at":1765700000200,"kind":"approval.resolved","n":4,"decision":"allow"}"#,
                                 level: "passive", id: Data(repeating: 1, count: 16), body: "Allowed from iPhone")),
                  now: now)
        else {
            Issue.record("not shown as alerts")
            return
        }
        #expect(late.body == "Bash: make" && late.category == shown.category && late.category == AlertCategory.approval)
        #expect(late.record?.approval?.n == 5 && r.records.get(key) == late.record && !late.sound)
        #expect(late.record?.isShown(title: late.title, subtitle: "", body: late.body) == true)
        // A correction about the earlier request, logged after the newer one opened, too.
        guard case .alert(let correction, _) = r.receive(
            try push(alert(kind: "approval.resolved",
                           event: #"{"s":"claude:1","seq":950,"at":1765700000300,"kind":"approval.resolved","n":4,"decision":"expired"}"#,
                           level: "passive", id: Data(repeating: 2, count: 16), body: "No longer waiting")),
            now: now)
        else {
            Issue.record("not shown as an alert")
            return
        }
        #expect(correction.body == "Bash: make" && correction.record?.approval?.n == 5)
    }

    @Test func anApprovalThatCantBeOrderedOnlyOpensQuietly() throws {
        let r = try receiver()
        // Another instance holds the lock past the wait.
        try FileManager.default.createDirectory(at: r.records.directory, withIntermediateDirectories: true)
        let fd = open(r.records.directory.appending(path: ".lock").path(percentEncoded: false), O_CREAT | O_RDWR, 0o600)
        #expect(fd >= 0 && flock(fd, LOCK_EX) == 0)
        defer { close(fd) }
        guard case .alert(let p, let key) = r.receive(try push(alert(event: approvalEvent())), now: now) else {
            Issue.record("not shown as an alert")
            return
        }
        #expect(p.category == AlertCategory.approvalOpen && p.record == nil && r.records.get(key) == nil)
        #expect(p.level == .passive && !p.sound)
        #expect(r.records.latestApproval(host: hostID.text, session: "claude:1") == nil)
    }

    @Test func aPartialDiffWithholdsAllow() throws {
        let event = approvalEvent(diffPartial: true)
        guard case .alert(let p, _) = try receiver().receive(try push(alert(event: event)), now: now) else {
            Issue.record("not shown as an alert")
            return
        }
        #expect(p.category == AlertCategory.approvalOpen && p.record?.approval?.complete == false)
        #expect(p.record?.approval?.diffPartial == true)
        #expect(AlertAction.offered(for: p.record, approvalsOpenApp: false, nowMS: nowMS) == [.deny, .open])
    }

    @Test func allowForThisSessionNeedsTheRulesItAdds() throws {
        guard case .alert(let p, _) = try receiver().receive(try push(alert(event: approvalEvent(rules: nil))), now: now)
        else {
            Issue.record("not shown as an alert")
            return
        }
        #expect(AlertAction.offered(for: p.record, approvalsOpenApp: false, nowMS: nowMS) == [.allow, .deny])
        #expect(throws: ActionRefusal.notOffered) { try AlertCommand.make(.allowSession, record: p.record, nowMS: nowMS) }
        // Past wait_until: only Open.
        #expect(AlertAction.offered(for: p.record, approvalsOpenApp: false, nowMS: nowMS + 60_000) == [.open])
    }

    @Test func sessionRulesReadAsLines() {
        let rules: JSONValue = .array([
            .object(["type": .string("addRules"), "behavior": .string("allow"), "rules": .array([
                .object(["toolName": .string("Bash"), "ruleContent": .string("npm run *")]),
                .object(["toolName": .string("WebFetch")]),
            ])]),
            .object(["type": .string("addDirectories"), "directories": .array([.string("/work/other")])]),
            .object(["type": .string("setMode"), "mode": .string("acceptEdits")]),
            .object(["type": .string("unknown"), "x": .integer(1)]),
            // What takes rules away says so, an empty replacement included.
            .object(["type": .string("replaceRules"), "behavior": .string("ask"), "rules": .array([])]),
            .object(["type": .string("removeRules"), "behavior": .string("deny"), "rules": .array([
                .object(["toolName": .string("Bash"), "ruleContent": .string("rm *")]),
            ])]),
            .object(["type": .string("addRules"), "behavior": .string("deny"), "rules": .array([
                .object(["toolName": .string("Read")]),
            ])]),
            .object(["type": .string("addRules"), "rules": .array([.object(["toolName": .string("Bash")])])]),
            .object(["type": .string("replaceRules"), "behavior": .string("[REDACTED]"), "rules": .array([])]),
            .object(["type": .string("removeDirectories"), "directories": .array([.string("/work/reports")])]),
            // Masked in part, or of a shape not read: shown as it is.
            .object(["type": .string("addRules"), "behavior": .string("allow"), "rules": .array([
                .object(["toolName": .string("Bash"), "ruleContent": .string("curl -H [REDACTED] *")]),
            ])]),
            .object(["type": .string("addRules"), "behavior": .string("allow"), "rules": .array([
                .object(["toolName": .string("Bash"), "ruleContent": .integer(1)]),
            ])]),
            .object(["type": .string("addRules"), "behavior": .string("allow"), "rules": .array([
                .object(["toolName": .string("Bash"), "ruleContent": .null]),
            ])]),
        ])
        #expect(SessionRules.lines(rules) == [
            "Bash(npm run *)", "WebFetch", "Access to /work/other", "Mode: acceptEdits", #"{"type":"unknown","x":1}"#,
            "Removes every ask rule", "Removes the deny rule Bash(rm *)", "Deny: Read",
            #"{"rules":[{"toolName":"Bash"}],"type":"addRules"}"#,
            #"{"behavior":"[REDACTED]","rules":[],"type":"replaceRules"}"#, "Removes the added directory /work/reports",
            #"{"behavior":"allow","rules":[{"ruleContent":"curl -H [REDACTED] *","toolName":"Bash"}],"type":"addRules"}"#,
            #"{"behavior":"allow","rules":[{"ruleContent":1,"toolName":"Bash"}],"type":"addRules"}"#,
            #"{"behavior":"allow","rules":[{"ruleContent":null,"toolName":"Bash"}],"type":"addRules"}"#,
        ])
        #expect(SessionRules.lines(nil).isEmpty && SessionRules.lines(.array([])).isEmpty)
        // Raw JSON next to it: Allow for this session isn't offered on the notification.
        #expect(!SessionRules.allKnown(rules) && SessionRules.allKnown(nil))
        #expect(SessionRules.allKnown(.array([.object([
            "type": .string("addRules"), "behavior": .string("allow"),
            "rules": .array([.object(["toolName": .string("Bash"), "ruleContent": .string("ls")])]),
        ])])))
        #expect(!SessionRules.allKnown(.array([.object([
            "type": .string("addDirectories"), "directories": .array([.string("/work/[REDACTED]")]),
        ])])))
    }

    @Test func anApprovalWithoutItsEventOnlyOpens() throws {
        guard case .alert(let p, _) = try receiver().receive(try push(alert(complete: false)), now: now) else {
            Issue.record("not shown as an alert")
            return
        }
        #expect(p.category == AlertCategory.approvalOpen && p.record == nil)
    }

    @Test func repliesAndStopsBindToTheEpochTheEventAndTheTurn() throws {
        let event = #"{"s":"claude:1","seq":900,"at":1765700000123,"kind":"message.assistant","final":true,"markdown":"Which one?"}"#
        for (kind, running, category) in [
            ("question", true, AlertCategory.questionRunning), ("question", false, AlertCategory.question),
            ("turn", false, AlertCategory.turn), ("turn", true, AlertCategory.turnRunning),
        ] {
            let r = try receiver()
            let id = Data((0..<16).map { _ in UInt8.random(in: 0...255) })
            guard case .alert(let p, _) = r.receive(
                try push(alert(kind: kind, event: event, level: "active", running: running, id: id)), now: now)
            else {
                Issue.record("not shown as an alert")
                return
            }
            #expect(p.category == category)
            #expect(p.record?.turn == AlertRecord.Turn(epoch: 3, afterSeq: 900, gen: 12, running: running))
        }
    }

    @Test func aReplyNeedsTheEventItAnswers() throws {
        guard case .alert(let p, _) = try receiver().receive(try push(alert(kind: "question")), now: now) else {
            Issue.record("not shown as an alert")
            return
        }
        #expect(p.category == nil && p.record == nil)
    }

    @Test func otherKindsShowWithoutReplies() throws {
        for (i, (kind, category)) in [("problem", AlertCategory.problem), ("connection", nil), ("approval.resolved", nil)]
            .enumerated()
        {
            let id = Data(repeating: UInt8(i + 1), count: 16)
            guard case .alert(let p, _) = try receiver().receive(
                try push(alert(kind: kind, level: "passive", id: id)), now: now)
            else {
                Issue.record("not shown as an alert")
                return
            }
            #expect(p.category == category && p.record == nil)
            #expect(p.level == .passive && !p.sound)
        }
    }

    @Test func anAlertSeenBeforeShowsNothingNew() throws {
        let r = try receiver()
        let event = #"{"s":"claude:1","seq":900,"at":1765700000123,"kind":"message.assistant","final":true,"markdown":"Which one?"}"#
        let userInfo = try push(alert(kind: "question", event: event, level: "active"))
        guard case .alert = r.receive(userInfo, now: now) else {
            Issue.record("not shown as an alert")
            return
        }
        #expect(r.receive(userInfo, now: now + 60) == .generic(why: "an alert seen before"))
        // Shared: another receiver (the next extension process) sees it too.
        #expect(try receiver().receive(userInfo, now: now + 60) == .generic(why: "an alert seen before"))
    }

    @Test func aReplayedApprovalShowsTheLatestAgain() throws {
        // Under the same collapse id: its own text, or generic text, would replace the
        // withdrawal shown.
        let r = try receiver()
        let request = try push(alert(event: approvalEvent()))
        guard case .alert(let first, _) = r.receive(request, now: now) else {
            Issue.record("not shown as an alert")
            return
        }
        guard case .alert(let again, _) = try receiver().receive(request, now: now + 30) else {
            Issue.record("not shown as an alert")
            return
        }
        #expect(again.body == first.body && again.record == first.record && !again.sound && again.level == .passive)
        let resolved = #"{"s":"claude:1","seq":813,"at":1765700000200,"kind":"approval.resolved","n":4,"decision":"allow"}"#
        _ = r.receive(try push(alert(kind: "approval.resolved", event: resolved, level: "passive",
                                     id: Data(repeating: 1, count: 16), body: "Allowed from iPhone")), now: now + 40)
        guard case .alert(let replayed, _) = r.receive(request, now: now + 60) else {
            Issue.record("not shown as an alert")
            return
        }
        #expect(replayed.body == "Allowed from iPhone" && replayed.record == nil && replayed.category == nil)
        // The withdrawal told this device the request is no longer open.
        #expect(r.records.isResolved(host: hostID.text, session: "claude:1", n: 4))
    }

    @Test func whatDoesntCheckOutKeepsTheGenericText() throws {
        let r = try receiver()
        // Sealed by another key than the paired host's.
        let other = P256.Signing.PrivateKey()
        let forged = try Sealed.seal(
            .push, hostID: hostID, deviceID: device.deviceKeys.id, signer: other, recipient: device.box.publicKey,
            payload: alert(event: approvalEvent()))
        let userInfo: [AnyHashable: Any] = ["denrei": ["v": 1, "f": hostID.text, "s": Base64URL.encode(forged)]]
        guard case .generic = r.receive(userInfo, now: now) else {
            Issue.record("a forged alert was shown")
            return
        }
        // From a host that isn't paired.
        let stranger: [AnyHashable: Any] = ["denrei": ["v": 1, "f": KeyID(publicKey: other.publicKey).text, "s": "AAAA"]]
        #expect(r.receive(stranger, now: now) == .generic(why: "from no paired Mac"))
        // Not a denrei push.
        #expect(r.receive(["aps": [:]], now: now) == .generic(why: "not a sealed push"))
        // Without the device's box key.
        var keyless = r
        keyless.box = nil
        #expect(keyless.receive(try push(alert()), now: now) == .generic(why: "no device keys"))
    }

    @Test func signalingIsLeftToTheApp() throws {
        let answer = Data(#"{"t":"rtc.answer","id":"AAAAAAAAAAAAAAAAAAAAAA","expires":1765700300}"#.utf8)
        #expect(try receiver().receive(try push(answer), now: now) == .signaling)
    }

    @Test func anEventOfAnotherSessionIsntTheAlerts() throws {
        let event = approvalEvent().replacingOccurrences(of: #""s":"claude:1""#, with: #""s":"claude:2""#)
        guard case .alert(let p, _) = try receiver().receive(try push(alert(event: event)), now: now) else {
            Issue.record("not shown as an alert")
            return
        }
        #expect(p.category == AlertCategory.approvalOpen && p.record == nil)
    }

    // MARK: Records

    @Test func recordsAreWrittenOnceAndPruned() throws {
        let records = AlertRecords(directory: dir.appending(path: "records"))
        let first = AlertRecord(
            host: "h", session: "s", agent: .claude, title: "a", body: "b", created: now, approval: nil, turn: nil)
        var second = first
        second.title = "changed"
        let key = AlertRecords.key(sealed: Data("x".utf8))
        try records.put(first, key: key)
        try records.put(second, key: key)
        #expect(records.get(key) == first)
        #expect(records.get("../x") == nil)
        // By the files' dates.
        let today = unixNow()
        records.prune(now: today)
        #expect(records.get(key) == first)
        records.prune(now: today + AlertRecords.lifetime + 60)
        #expect(records.get(key) == nil)
        // At most so often, as the extension prunes.
        try records.put(first, key: key)
        records.pruneNow(now: today + AlertRecords.lifetime + 60)
        try records.put(first, key: AlertRecords.key(sealed: Data("y".utf8)))
        records.pruneNow(now: today + AlertRecords.lifetime + 120)
        #expect(records.get(AlertRecords.key(sealed: Data("y".utf8))) == first)
    }

    @Test func anAlertFromLongAgoShowsNothing() throws {
        // Its id may be forgotten by now: shown again, it would be a replay.
        let r = try receiver()
        let late = now + SeenAlerts.maxAge + 60
        #expect(r.receive(try push(alert(event: approvalEvent())), now: late)
            == .generic(why: "an alert seen before, or from long ago"))
        // Without an event, there's nothing to act on.
        guard case .alert(let p, _) = r.receive(try push(alert(kind: "connection", id: Data(repeating: 8, count: 16))), now: late)
        else {
            Issue.record("not shown as an alert")
            return
        }
        #expect(p.record == nil && p.category == nil)
    }

    @Test func anActionTakesOnlyTheTextTheExtensionShowed() {
        let record = approvalRecord()
        #expect(record.isShown(title: "t", subtitle: "", body: "b"))
        #expect(!record.isShown(title: "denrei", subtitle: "", body: "New activity"))
        #expect(!record.isShown(title: "t", subtitle: "", body: "Reply to approve"))
        #expect(!record.isShown(title: "t", subtitle: "Reply yes to deploy", body: "b"))
    }

    // MARK: Commands

    func approvalRecord(complete: Bool = true, agent: Agent = .claude) -> AlertRecord {
        AlertRecord(
            host: hostID.text, session: "claude:1", agent: agent, title: "t", body: "b", created: now,
            approval: .init(
                n: 4, tool: "Bash", summary: "ls", input: .object([:]),
                sessionRules: .array([.object(["type": .string("addRules"), "behavior": .string("allow"), "rules": .array([
                    .object(["toolName": .string("Bash"), "ruleContent": .string("ls")]),
                ])])]),
                digest: "ZGlnZXN0", diff: nil, diffPartial: nil, command: "ls", cwd: nil,
                options: [.allow, .allowSession, .deny], waitUntil: nowMS + 60_000, complete: complete),
            turn: nil)
    }

    func json(_ command: Command) throws -> [String: Any] {
        try JSONSerialization.jsonObject(with: JSONEncoder().encode(command)) as! [String: Any]
    }

    @Test func aDecisionCarriesTheDigestAndTheTimeOfTheTap() throws {
        let c = try json(AlertCommand.make(.allow, record: approvalRecord(), nowMS: nowMS, commandID: "c1"))
        #expect(c["t"] as? String == "cmd" && c["op"] as? String == "approval.decide")
        #expect(c["s"] as? String == "claude:1" && c["n"] as? Int == 4 && c["decision"] as? String == "allow")
        #expect(c["digest"] as? String == "ZGlnZXN0")
        #expect(c["command_id"] as? String == "c1" && c["id"] as? String == "c1")
        #expect((c["sent_at"] as? NSNumber)?.int64Value == nowMS)
        let s = try json(AlertCommand.make(.allowSession, record: approvalRecord(), nowMS: nowMS))
        #expect(s["decision"] as? String == "allow_session")
        let d = try json(AlertCommand.make(.deny, record: approvalRecord(complete: false), nowMS: nowMS))
        #expect(d["decision"] as? String == "deny")
    }

    @Test func allowNeedsTheCompleteInputAndTime() {
        #expect(throws: ActionRefusal.notOffered) {
            try AlertCommand.make(.allow, record: approvalRecord(complete: false), nowMS: nowMS)
        }
        #expect(throws: ActionRefusal.notOffered) {
            try AlertCommand.make(.allowSession, record: approvalRecord(agent: .codex), nowMS: nowMS)
        }
        #expect(throws: ActionRefusal.expired) {
            try AlertCommand.make(.deny, record: approvalRecord(), nowMS: nowMS + 60_000)
        }
        #expect(throws: ActionRefusal.noRecord) { try AlertCommand.make(.allow, record: nil, nowMS: nowMS) }
        #expect(throws: ActionRefusal.notOffered) { try AlertCommand.make(.reply, record: approvalRecord(), text: "x", nowMS: nowMS) }
    }

    @Test func repliesAndStopsAreBound() throws {
        var record = approvalRecord()
        record.approval = nil
        record.turn = .init(epoch: 3, afterSeq: 900, gen: 12, running: true)
        let r = try json(AlertCommand.make(.reply, record: record, text: "  yes  ", nowMS: nowMS))
        #expect(r["op"] as? String == "prompt.send" && r["text"] as? String == "yes")
        #expect(r["epoch"] as? Int == 3 && r["after_seq"] as? Int == 900 && r["attachments"] == nil)
        let s = try json(AlertCommand.make(.stop, record: record, nowMS: nowMS))
        #expect(s["op"] as? String == "turn.stop" && s["gen"] as? Int == 12)
        #expect(throws: ActionRefusal.emptyReply) { try AlertCommand.make(.reply, record: record, text: " ", nowMS: nowMS) }
        record.turn?.running = false
        #expect(throws: ActionRefusal.notOffered) { try AlertCommand.make(.stop, record: record, nowMS: nowMS) }
    }

    @Test func aShortenedApprovalIsOrderedByItsNumberAndSeq() throws {
        let r = try receiver()
        let resolved = #"{"s":"claude:1","seq":813,"at":1765700000200,"kind":"approval.resolved","n":4,"decision":"allow"}"#
        _ = r.receive(try push(alert(kind: "approval.resolved", event: resolved, level: "passive",
                                     id: Data(repeating: 1, count: 16), body: "Allowed from iPhone")), now: now)
        // The request, without its event, late.
        guard case .alert(let late, _) = r.receive(
            try push(alert(complete: false, id: Data(repeating: 2, count: 16), extra: #","n":4,"seq":812"#)), now: now + 1)
        else {
            Issue.record("not shown as an alert")
            return
        }
        #expect(late.body == "Allowed from iPhone" && late.record == nil && !late.sound)
        // Its number must agree with its event.
        #expect(r.receive(try push(alert(event: approvalEvent(), id: Data(repeating: 3, count: 16), extra: #","n":5"#)), now: now)
            == .generic(why: "an alert that can't be read"))
    }

    @Test func aWithdrawalLongAfterItsEventStillShows() throws {
        let r = try receiver()
        let resolved = #"{"s":"claude:1","seq":813,"at":1765700000200,"kind":"approval.resolved","n":4,"decision":"expired"}"#
        guard case .alert(let p, _) = r.receive(
            try push(alert(kind: "approval.resolved", event: resolved, level: "passive", body: "No longer waiting")),
            now: now + SeenAlerts.maxAge + 3600)
        else {
            Issue.record("not shown as an alert")
            return
        }
        #expect(p.body == "No longer waiting")
    }

    @Test func numbersShowAsSentOrAllowIsWithheld() throws {
        #expect(JSONReadBack.exact(Data(#"{"a":[1,-2,0.5,1e-7,3.25E+2,true,false,null,"x 1e999 \" 18446744073709551616"]}"#.utf8)))
        for inexact in ["18446744073709551616", "9223372036854775808", "0.10000000000000000001", "1e400", "123456789012345678.5",
                        "-0", "-0.0"] {
            #expect(!JSONReadBack.exact(Data(#"{"a":\#(inexact)}"#.utf8)), "\(inexact)")
        }
        // Keys that read as one string: one would replace the other.
        #expect(!JSONReadBack.exact(Data(#"{"x":{"\u00e9":1,"e\u0301":2}}"#.utf8)))
        #expect(!JSONReadBack.exact(Data(#"{"a":1,"a":2}"#.utf8)))
        #expect(JSONReadBack.exact(Data(#"{"a":{"a":1},"b":[{"a":2},{"a":"a"}],"c":"a"}"#.utf8)))
        let input = #"{"command":"ls","count":18446744073709551616}"#
        guard case .alert(let p, _) = try receiver().receive(try push(alert(event: approvalEvent(input: input))), now: now) else {
            Issue.record("not shown as an alert")
            return
        }
        #expect(p.record?.approval?.complete == false && p.category == AlertCategory.approvalOpen)
        // In the app too: a request whose text was at hand.
        let frame = Data(#"{"t":"event",\#(approvalEvent(input: input).dropFirst())"#.utf8)
        guard case .event(let e) = try ServerMessage(json: frame), case .approvalRequested(let a) = e.body else {
            Issue.record("not an approval")
            return
        }
        #expect(!a.exactNumbers)
    }

    @Test func partlyMaskedSessionRulesWithholdAllow() throws {
        let event = approvalEvent().replacingOccurrences(of: #""n":4,"#, with: #""n":4,"session_rules_partial":true,"#)
        guard case .alert(let p, _) = try receiver().receive(try push(alert(event: event)), now: now) else {
            Issue.record("not shown as an alert")
            return
        }
        #expect(p.record?.approval?.complete == false && p.record?.approval?.hasSessionRules == false)
    }

    @Test func aRecordFromBeforeAllowsNothing() throws {
        // Stored before `complete` also meant "reads back as sent".
        let records = AlertRecords(directory: dir.appending(path: "alerts"))
        let key = AlertRecords.key(sealed: Data("old".utf8))
        let old = String(decoding: try JSONEncoder().encode(approvalRecord()), as: UTF8.self)
            .replacingOccurrences(of: "complete_as_sent", with: "complete")
        try FileManager.default.createDirectory(at: records.directory, withIntermediateDirectories: true)
        try Data(old.utf8).write(to: records.directory.appending(path: "\(key).json"))
        #expect(records.get(key) == nil)
    }

    @Test func aReplayDoesntBringBackItsOwnRecord() throws {
        let r = try receiver()
        let a = try push(alert(event: approvalEvent()))
        guard case .alert(_, let keyA) = r.receive(a, now: now) else {
            Issue.record("not shown as an alert")
            return
        }
        // A newer request, shown with the same text.
        let newer = approvalEvent().replacingOccurrences(of: #""n":4"#, with: #""n":5"#)
            .replacingOccurrences(of: #""seq":812"#, with: #""seq":900"#)
        guard case .alert(let b, _) = r.receive(try push(alert(event: newer, id: Data(repeating: 1, count: 16))), now: now)
        else {
            Issue.record("not shown as an alert")
            return
        }
        guard case .alert(let replayed, let key) = r.receive(a, now: now + 10) else {
            Issue.record("not shown as an alert")
            return
        }
        // The newer one's text, quietly, with nothing to act on: not A's record (it would
        // show under B's text), nor B's (an action already taken on A would answer B).
        #expect(key == keyA && replayed.body == b.body && replayed.record == nil)
        #expect(r.records.get(keyA)?.approval == nil && r.records.get(keyA)?.session == "claude:1")
    }

    @Test func aWithdrawalOpensItsSession() throws {
        let r = try receiver()
        let resolved = #"{"s":"claude:1","seq":813,"at":1765700000200,"kind":"approval.resolved","n":4,"decision":"allow"}"#
        guard case .alert(let p, let key) = r.receive(
            try push(alert(kind: "approval.resolved", event: resolved, level: "passive", body: "Allowed from iPhone")), now: now)
        else {
            Issue.record("not shown as an alert")
            return
        }
        // Nothing to act on, but its session to open.
        #expect(p.record == nil)
        let route = try #require(r.records.get(key))
        #expect(route.session == "claude:1" && route.approval == nil && route.turn == nil)
        #expect(route.isShown(title: p.title, subtitle: "", body: p.body))
        #expect(AlertAction.offered(for: route, approvalsOpenApp: false, nowMS: nowMS) == [.open])
    }

    @Test func aRecordLeftHalfWrittenIsReplaced() throws {
        let records = AlertRecords(directory: dir.appending(path: "alerts"))
        let key = AlertRecords.key(sealed: Data("x".utf8))
        try FileManager.default.createDirectory(at: records.directory, withIntermediateDirectories: true)
        try Data("{\"host".utf8).write(to: records.directory.appending(path: "\(key).json"))
        try records.put(approvalRecord(), key: key)
        #expect(records.get(key) == approvalRecord())
        // A whole one stays.
        var other = approvalRecord()
        other.body = "other"
        try records.put(other, key: key)
        #expect(records.get(key) == approvalRecord())
    }

    // MARK: Outbox and sending

    @Test func theOutboxNeverDropsWhatWaits() throws {
        let url = dir.appending(path: "outbox.json")
        let outbox = Outbox(url: url)
        func entry(_ i: Int) throws -> OutboxEntry {
            try OutboxEntry(
                command: try AlertCommand.make(.deny, record: approvalRecord(), nowMS: nowMS, commandID: "c\(i)"),
                host: "h", session: "s\(i)", summary: "Deny Bash", approval: 4)
        }
        for i in 0..<Outbox.maxEntries { #expect(try outbox.add(entry(i))) }
        #expect(throws: SharedFileError.self) { try outbox.add(entry(Outbox.maxEntries)) }
        #expect(outbox.entries.count == Outbox.maxEntries && outbox.entries.first?.commandID == "c0")
        // A file that doesn't decode is kept aside, not written over.
        try Data("not json".utf8).write(to: url)
        #expect(throws: SharedFileError.self) { try outbox.add(entry(0)) }
        let aside = try FileManager.default.contentsOfDirectory(atPath: dir.path(percentEncoded: false))
            .filter { $0.hasPrefix("outbox.json.invalid-") }
        #expect(aside.count == 1)
        #expect(try outbox.add(entry(0)))
    }

    @Test func anEntryIsKeptWithItsCommandIDAsItsID() throws {
        // A shared instruction, a Live Activity's Stop: made with an id of their own.
        let command = Command(.promptSend(session: "s", text: "hi"))
        #expect(command.id != command.commandID)
        let entry = try OutboxEntry(command: command, host: "h", session: "s", summary: OutboxEntry.sharedSummary)
        let object = try #require(try JSONSerialization.jsonObject(with: entry.json) as? [String: Any])
        #expect(object["id"] as? String == command.commandID && object["command_id"] as? String == command.commandID)
    }

    @Test func aResolvedRequestOrAnOverlongReplyIsNotKept() async throws {
        let outbox = Outbox(url: dir.appending(path: "outbox.json"))
        let records = AlertRecords(directory: dir.appending(path: "alerts"))
        let sender = ActionSender(outbox: outbox, records: records) { _ throws(GatewayError) in Issue.record("pushed") }
        let host = try pairedHost()
        records.markResolved(host: host.id.text, session: "claude:1", n: 4)
        #expect(await sender.act(.allow, record: approvalRecord(), host: host, keys: device.deviceKeys, nowMS: nowMS)
            == .refused(.resolved))
        var record = approvalRecord()
        record.approval = nil
        record.turn = .init(epoch: 3, afterSeq: 900, gen: nil, running: false)
        let text = String(repeating: "x", count: Channel.maxPlaintext)
        #expect(await sender.act(.reply, record: record, text: text, host: host, keys: device.deviceKeys, nowMS: nowMS)
            == .refused(.tooLong))
        #expect(outbox.entries.isEmpty)
    }

    @Test func theOutboxKeepsCommandsUntilTheirResult() throws {
        let outbox = Outbox(url: dir.appending(path: "outbox.json"))
        let c = try AlertCommand.make(.deny, record: approvalRecord(), nowMS: nowMS, commandID: "c1")
        let entry = try OutboxEntry(command: c, host: "h", session: "claude:1", summary: "Deny Bash", approval: 4)
        #expect(try outbox.add(entry))
        // One decision per approval.
        let again = try OutboxEntry(
            command: try AlertCommand.make(.allow, record: approvalRecord(), nowMS: nowMS, commandID: "c2"), host: "h",
            session: "claude:1", summary: "Allow Bash", approval: 4)
        #expect(try !outbox.add(again))
        #expect(outbox.answered(host: "h", session: "claude:1", n: 4))
        try outbox.pushed("c1", nowMS: nowMS + 5)
        #expect(outbox.entries(host: "h").first?.pushed == nowMS + 5)
        #expect(entry.stale(nowMS: nowMS + OutboxEntry.staleAfter + 1))
        let renewed = try #require(try outbox.renew("c1", nowMS: nowMS + 700_000))
        // Still maybe acted on: it went out as a push.
        #expect(renewed.pushed == nowMS + 5 && renewed.created == nowMS + 700_000 && renewed.first == nowMS)
        let sent = try JSONSerialization.jsonObject(with: renewed.json) as! [String: Any]
        #expect((sent["sent_at"] as? NSNumber)?.int64Value == nowMS + 700_000 && sent["command_id"] as? String == "c1")
        // Not past the time the Mac keeps its result, counted from the first tap.
        #expect(try outbox.renew("c1", nowMS: nowMS + OutboxEntry.renewableFor + 1) == nil)
        #expect(try outbox.remove("c1")?.commandID == "c1")
        #expect(outbox.entries.isEmpty)
    }

    @Test func anActionGoesOutAsAnUrgentSealedPush() async throws {
        let outbox = Outbox(url: dir.appending(path: "outbox.json"))
        let posted = Mutex<[PushBody]>([])
        let sender = ActionSender(outbox: outbox) { body throws(GatewayError) in posted.withLock { $0.append(body) } }
        let host = try pairedHost()
        let outcome = await sender.act(.allow, record: approvalRecord(), host: host, keys: device.deviceKeys, nowMS: nowMS)
        guard case .sent(let id) = outcome else {
            Issue.record("not sent: \(outcome)")
            return
        }
        let body = try #require(posted.withLock { $0.first })
        let request = try body.request.decode(RequestBody.self)
        #expect(request.kind == "sealed" && request.urgent == true && request.from == device.deviceKeys.id.text)
        guard case .string(let text)? = request.payload else {
            Issue.record("no payload")
            return
        }
        let opened = try Sealed.open(
            .command, hostID: hostID, deviceID: device.deviceKeys.id, sender: device.signing.publicKey,
            recipient: hostBox, sealed: Base64URL.decode(text))
        let command = try JSONSerialization.jsonObject(with: opened) as! [String: Any]
        #expect(command["command_id"] as? String == id && command["digest"] as? String == "ZGlnZXN0")
        #expect(outbox.entries.first?.pushed != nil)
        // The same approval isn't answered twice.
        #expect(await sender.act(.deny, record: approvalRecord(), host: host, keys: device.deviceKeys, nowMS: nowMS)
            == .refused(.answered))
    }

    @Test func aPushThatFailsLeavesTheCommandInTheOutbox() async throws {
        let outbox = Outbox(url: dir.appending(path: "outbox.json"))
        let sender = ActionSender(outbox: outbox) { _ throws(GatewayError) in throw .network("offline") }
        let outcome = await sender.act(
            .deny, record: approvalRecord(), host: try pairedHost(), keys: device.deviceKeys, nowMS: nowMS)
        guard case .notSent(let id, _) = outcome else {
            Issue.record("sent: \(outcome)")
            return
        }
        #expect(outbox.entries.map(\.commandID) == [id] && outbox.entries.first?.pushed == nil)
    }

    @Test func aReplyTooLongForAPushWaitsForAChannel() async throws {
        let outbox = Outbox(url: dir.appending(path: "outbox.json"))
        let sender = ActionSender(outbox: outbox) { _ throws(GatewayError) in Issue.record("pushed") }
        var record = approvalRecord()
        record.approval = nil
        record.turn = .init(epoch: 3, afterSeq: 900, gen: nil, running: false)
        let outcome = await sender.act(
            .reply, record: record, text: String(repeating: "あ", count: 2000), host: try pairedHost(),
            keys: device.deviceKeys, nowMS: nowMS)
        guard case .tooLarge = outcome else {
            Issue.record("not too large: \(outcome)")
            return
        }
        #expect(outbox.entries.count == 1)
    }

    @Test func anActionForAnotherHostsRecordIsRefused() async throws {
        let outbox = Outbox(url: dir.appending(path: "outbox.json"))
        let sender = ActionSender(outbox: outbox) { _ throws(GatewayError) in Issue.record("pushed") }
        var record = approvalRecord()
        record.host = KeyID(publicKey: P256.Signing.PrivateKey().publicKey).text
        #expect(await sender.act(.deny, record: record, host: try pairedHost(), keys: device.deviceKeys, nowMS: nowMS)
            == .refused(.noRecord))
        #expect(outbox.entries.isEmpty)
    }

    // MARK: Preferences

    @Test func preferencesReadWithDefaultsAndWriteEveryField() throws {
        let read = try JSONDecoder().decode(NotificationPrefs.self, from: Data(#"{"turn":"all"}"#.utf8))
        var expected = NotificationPrefs()
        expected.turn = .all
        #expect(read == expected)
        var prefs = NotificationPrefs()
        prefs.quiet = .init(start: 1320, end: 420, utcOffset: 32400)
        let c = try json(Command(.pushPrefs(prefs), id: "1", commandID: "c"))
        #expect(c["op"] as? String == "push.prefs")
        let p = c["prefs"] as! [String: Any]
        #expect(p["approval"] as? Bool == true && p["question"] as? Bool == true && p["turn"] as? String == "device")
        #expect(p["connection"] as? Bool == false && p["problem"] as? Bool == true && p["live_activity"] as? String == "minimal")
        #expect((p["quiet"] as? [String: Int]) == ["start": 1320, "end": 420, "utc_offset": 32400])
        #expect(try json(Command(.pushPrefs(NotificationPrefs())))["prefs"].map { ($0 as! [String: Any])["quiet"] == nil } == true)
        let state = try json(Command(.appState(foreground: false)))
        #expect(state["op"] as? String == "app.state" && state["foreground"] as? Bool == false)
    }
}
