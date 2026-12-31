import CryptoKit
import Foundation
import Testing

@testable import DenreiKit

@Suite struct EncodingTests {
    @Test func base64URLIsStrict() throws {
        for n in 0..<8 {
            let bytes = Data((0..<n).map { UInt8(truncatingIfNeeded: $0 * 37 + 200) })
            let text = Base64URL.encode(bytes)
            #expect(!text.contains("=") && !text.contains("+") && !text.contains("/"))
            #expect(try Base64URL.decode(text) == bytes)
        }
        #expect(Base64URL.encode(Data([0xfb, 0xff])) == "-_8")
        for bad in ["QQ==", "QR", "Q", "QUJD+", "QU JD", "QUJD/"] {
            #expect(throws: DenreiError.encoding("base64")) { try Base64URL.decode(bad) }
        }
    }

    @Test func idsAreStrict() throws {
        let id = try KeyID(bytes: Data(repeating: 0xab, count: 16))
        #expect(id.text.count == 26 && id.text == id.text.lowercased())
        #expect(try KeyID(text: id.text) == id)
        for bad in [String(id.text.dropLast()), id.text + "a", String(id.text.dropLast()) + "1",
                    String(id.text.dropLast()) + "b", String(id.text.dropLast()) + "\u{212A}"] {
            #expect(throws: DenreiError.encoding("id")) { try KeyID(text: bad) }
        }
        #expect(throws: DenreiError.encoding("id")) { try KeyID(bytes: Data(count: 15)) }
    }
}

@Suite struct MessageTests {
    func json(_ value: some Encodable) throws -> [String: Any] {
        try JSONSerialization.jsonObject(with: JSONEncoder().encode(value)) as! [String: Any]
    }

    func decode(_ text: String) throws -> ServerMessage { try ServerMessage(json: Data(text.utf8)) }

    @Test func commandEncoding() throws {
        let at = Date(timeIntervalSince1970: 5)
        let c = Command(.approvalDecide(session: "claude:x", n: 2, decision: .allowSession), id: "1", commandID: "c1", sentAt: at)
        let j = try json(c)
        #expect(j as NSDictionary == [
            "t": "cmd", "id": "1", "command_id": "c1", "sent_at": 5000, "op": "approval.decide",
            "s": "claude:x", "n": 2, "decision": "allow_session",
        ] as NSDictionary)
        let p = try json(Command(.promptSend(session: "codex:y", text: "hi"), id: nil, commandID: "c2", sentAt: at))
        #expect(p as NSDictionary == [
            "t": "cmd", "command_id": "c2", "sent_at": 5000, "op": "prompt.send", "s": "codex:y", "text": "hi",
        ] as NSDictionary)
        #expect(try json(Command(.turnStop(session: "s")))["op"] as? String == "turn.stop")
        #expect(try json(Command(.sessionRcOff(session: "s")))["op"] as? String == "session.rc_off")
        #expect(try json(Command(.sessionRename(session: "s", label: "l")))["label"] as? String == "l")
    }

    @Test func commandIDsAreUUIDv7() throws {
        let at = Date(timeIntervalSince1970: 1765700000.123)
        let id = UUIDv7.make(at: at)
        #expect(UUID(uuidString: id) != nil && id == id.lowercased())
        let hex = id.replacingOccurrences(of: "-", with: "")
        #expect(UInt64(hex.prefix(12), radix: 16) == 1765700000123)
        #expect(hex[hex.index(hex.startIndex, offsetBy: 12)] == "7")
        #expect("89ab".contains(hex[hex.index(hex.startIndex, offsetBy: 16)]))
        #expect(UUIDv7.make() != UUIDv7.make())
    }

    @Test func welcome() throws {
        let msg = try decode("""
            {"t":"welcome","host":{"name":"mac","version":"0.1.0","agents":{"claude":"2.1"}},"clock":7,
             "sessions":[{"id":"claude:a","agent":"claude","cwd":"/w","surface":"terminal","rc":true,
                          "status":"active","turn":"awaiting_approval","synced":true,"queue":1,"last_seq":9,
                          "launch":{"attach_hint":"claude attach a"},"future":1},
                         {"agent":"claude"}],
             "gaps":{"claude:a":"truncated"},"later":true}
            """)
        guard case .welcome(let w) = msg else { Issue.record("not welcome"); return }
        #expect(w.host.name == "mac" && w.host.agents == ["claude": "2.1"] && w.clock == 7)
    }

    @Test func commandsOfASession() throws {
        let at = Date(timeIntervalSince1970: 5)
        #expect(try json(Command(.sessionCommand(session: "claude:x", name: "usage"), id: "1", commandID: "c", sentAt: at))
            as NSDictionary == ["t": "cmd", "id": "1", "command_id": "c", "sent_at": 5000, "op": "session.command",
                                "s": "claude:x", "name": "usage"] as NSDictionary)
        let sent = try json(Command(.promptSend(session: "claude:x", text: "/a", command: PromptCommand(name: "a")),
                                    id: "1", commandID: "c", sentAt: at))
        #expect(sent["command"] as? NSDictionary == ["name": "a"] as NSDictionary)
        #expect(Command.Op.commandsList(session: "claude:x").channelOnly)
        #expect(Command.Op.sessionCommand(session: "claude:x", name: "usage").channelOnly)
        #expect(Command.channelOnlyOps.isSuperset(of: ["commands.list", "session.command", "session.close"]))
        #expect(Command.Op.taskStop(session: "claude:x").channelOnly && Command.Op.scheduleCancel(session: "s", task: "t").channelOnly)
        #expect(Command.channelOnlyOps.isSuperset(of: ["tasks.list", "task.output", "task.stop", "schedule.cancel"]))
        #expect(Command.Op.sessionClose(session: "s").channelOnly)
        #expect(Command.Op.hostUsage.channelOnly && Command.channelOnlyOps.contains("host.usage"))
        #expect(try json(Command(.hostUsage, id: "1", commandID: "c", sentAt: at))["op"] as? String == "host.usage")
        #expect(!Command.Op.promptSend(session: "claude:x", text: "/a", command: PromptCommand(name: "a")).channelOnly)
    }

    @Test func launchCommands() throws {
        let at = Date(timeIntervalSince1970: 5)
        #expect(try json(Command(.launchCandidates(agent: .codex), id: "1", commandID: "c", sentAt: at)) as NSDictionary == [
            "t": "cmd", "id": "1", "command_id": "c", "sent_at": 5000, "op": "launch.candidates", "agent": "codex",
        ] as NSDictionary)
        let page = try json(Command(.launchCandidates(agent: .claude, query: "rc", cursor: "50")))
        #expect(page["query"] as? String == "rc" && page["cursor"] as? String == "50")
        #expect(try json(Command(.launchStart(agent: .claude, path: "/w/r"), id: "2", commandID: "d", sentAt: at)) as NSDictionary == [
            "t": "cmd", "id": "2", "command_id": "d", "sent_at": 5000, "op": "launch.start", "agent": "claude", "path": "/w/r",
        ] as NSDictionary)
        let start = try json(Command(.launchStart(agent: .codex, path: "/w/r", worktree: true, prompt: "go")))
        #expect(start["worktree"] as? Bool == true && start["prompt"] as? String == "go")
        let end = try json(Command(.sessionEnd(.launch("k3"))))
        #expect(end["op"] as? String == "session.end" && end["launch"] as? String == "k3" && end["s"] == nil)
        #expect(try json(Command(.sessionEnd(.session("claude:n"))))["s"] as? String == "claude:n")
        #expect(Command.Op.launchStart(agent: .claude, path: "/").channelOnly)
        #expect(Command.Op.launchSettings(session: "claude:n", settings: LaunchSettings()).channelOnly)
        #expect(Command.channelOnlyOps.contains("launch.settings"))
        // All defaults: nothing but the session.
        let defaults = try json(Command(.launchSettings(session: "claude:n", settings: LaunchSettings())))
        #expect(defaults["op"] as? String == "launch.settings" && defaults["s"] as? String == "claude:n")
        #expect(defaults["model"] == nil && defaults["effort"] == nil && defaults["mode"] == nil)
        #expect(Command.Op.launchCandidates(agent: .claude).channelOnly && Command.Op.sessionEnd(.launch("k")).channelOnly)
        #expect(!Command.Op.turnStop(session: "s").channelOnly)
        #expect(Command.Op.launchModels(agent: .codex).channelOnly && Command.channelOnlyOps.contains("launch.models"))
        // Never in the outbox: it goes only on a channel.
        #expect(throws: OutboxEntry.ChannelOnly.self) {
            try OutboxEntry(command: Command(.sessionEnd(.session("claude:n"))), host: "h", session: "claude:n", summary: "End")
        }
    }

    @Test func jsonValuesKeepIntegersExact() throws {
        let text = #"{"big":9007199254740993,"neg":-9223372036854775808,"frac":1.5,"huge":1e300,"t":true}"#
        let v = try JSONDecoder().decode(JSONValue.self, from: Data(text.utf8))
        #expect(v == .object([
            "big": .integer(9_007_199_254_740_993), "neg": .integer(.min), "frac": .number(1.5),
            "huge": .number(1e300), "t": .bool(true),
        ]))
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        let back = String(decoding: try encoder.encode(v), as: UTF8.self)
        #expect(back.contains(#""big":9007199254740993"#) && back.contains(#""neg":-9223372036854775808"#))
        #expect(back.contains(#""frac":1.5"#))
    }

    @Test func resultsAndUnknownTypes() throws {
        guard case .result(let r) = try decode(#"{"t":"result","id":"1","command_id":"c","ok":false,"code":"no_session","message":"unknown session"}"#)
        else { Issue.record("result"); return }
        #expect(r.id == "1" && r.commandID == "c" && !r.ok && r.code == "no_session" && r.data == nil)
        guard case .unknown(type: "rtc.offer") = try decode(#"{"t":"rtc.offer","sdp":""}"#) else {
            Issue.record("unknown"); return
        }
        // An entry of a log is the core's to read, once it is one.
        guard case .event = try decode(#"{"t":"event","s":"x","seq":1,"kind":"future.kind"}"#) else {
            Issue.record("event"); return
        }
        for part in [#""s":"x""#, #""s":"x","seq":1"#, #""seq":1,"kind":"notice""#] {
            #expect(throws: (any Error).self) { try decode(#"{"t":"event","# + part + "}") }
        }
        #expect(throws: (any Error).self) { try decode(#"{"t":"side.partial","s":"x","side":"y","command_id":"c"}"#) }
    }

    /// What a newer Mac adds without a new revision: fields, and result codes, which read
    /// as they came (docs/spec/05-protocol.md#versions-and-compatibility).
    @Test func aNewerMacsAdditionsAreRead() throws {
        guard case .welcome(let w) = try decode(
            #"{"t":"welcome","host":{"name":"mac","version":"9.0.0","new":{"x":1}},"clock":1,"sessions":[],"new":[1],"rev":1}"#)
        else { Issue.record("welcome"); return }
        #expect(w.host.name == "mac")
        guard case .result(let r) = try decode(
            #"{"t":"result","command_id":"c","ok":false,"code":"brand_new","message":"something new","detail":{"code":"brand_new"},"new":true}"#)
        else { Issue.record("result"); return }
        #expect(r.code == "brand_new" && r.message?.userText == "something new")
    }
}

@Suite struct StoredTests {
    @Test func storedIdentitiesRoundTrip() throws {
        let keys = SoftwareDeviceKeys()
        let back = try JSONDecoder().decode(SoftwareDeviceKeys.self, from: JSONEncoder().encode(keys))
        #expect(back.signing.rawRepresentation == keys.signing.rawRepresentation)
        #expect(back.box.rawRepresentation == keys.box.rawRepresentation)
        let hostKey = P256.Signing.PrivateKey().publicKey
        let host = PairedHost(
            key: hostKey, name: "mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
            discoveryKey: DiscoveryKey(key: Data(repeating: 9, count: 32), epoch: 4), lastAddress: "[fe80::1%en0]:7400", enrollment: 1_765_600_000_000)
        let data = try JSONEncoder().encode(host)
        let h = try JSONDecoder().decode(PairedHost.self, from: data)
        #expect(h.id == host.id && h.id == KeyID(publicKey: hostKey))
        #expect(h.key.sec1 == hostKey.sec1 && h.name == "mac" && h.discoveryKey == host.discoveryKey)
        #expect(h.discoveryEpoch == 4)
        #expect(h.lastAddress == "[fe80::1%en0]:7400")
        let object = try JSONSerialization.jsonObject(with: data) as! [String: Any]
        var wrong = object
        wrong["id"] = KeyID(publicKey: P256.Signing.PrivateKey().publicKey).text
        var short = object
        short["discovery_key"] = Base64URL.encode(Data(count: 31))
        for bad in [wrong, short] {
            #expect(throws: (any Error).self) {
                try JSONDecoder().decode(PairedHost.self, from: JSONSerialization.data(withJSONObject: bad))
            }
        }
        // A host stored without a discovery key still loads (it can only be reached at an
        // address), and fields this version doesn't know are ignored.
        var bare = object
        bare["discovery_key"] = nil
        bare["unknown"] = 1
        let reloaded = try JSONDecoder().decode(PairedHost.self, from: JSONSerialization.data(withJSONObject: bare))
        #expect(reloaded.discoveryKey == nil && reloaded.discoveryEpoch == 0)
        // One stored without its epoch reads as epoch 0.
        var old = object
        old["discovery_epoch"] = nil
        let first = try JSONDecoder().decode(PairedHost.self, from: JSONSerialization.data(withJSONObject: old))
        #expect(first.discoveryKey == host.discoveryKey && first.discoveryEpoch == 0)
    }

    @Test func jsonTextEscapesAsSerdeDoes() {
        let text = JSONText.object([("a", .string("q\"\\/\n\u{01}é")), ("b", .uint(.max)), ("c", .bool(false))])
        #expect(text.serialized == #"{"a":"q\"\\/\n\u0001é","b":18446744073709551615,"c":false}"#)
    }
}
