import CryptoKit
import Foundation
import Testing

@testable import DenreiKit

/// Checks this package against `protocol/vectors/denrei-1.json`.
@Suite struct VectorTests {
    let v = Vectors.shared

    @Test func keysAndIDs() throws {
        for key in v.keys {
            let sk = try P256.Signing.PrivateKey(rawRepresentation: key.secret)
            #expect(sk.publicKey.sec1 == key.public)
            let id = KeyID(publicKey: sk.publicKey)
            #expect(id.bytes == key.id_hex)
            #expect(id.text == key.id)
            #expect(try KeyID(text: key.id) == id)
            #expect(try KeyID(text: key.id.uppercased()) == id)
            #expect(try P256.Signing.PublicKey(sec1: key.public).sec1 == key.public)
        }
    }

    @Test(arguments: Vectors.shared.handshakes.map(\.name))
    func handshake(name: String) throws {
        let hs = v.handshakes.first { $0.name == name }!
        let mode = try #require(HandshakeMode(rawValue: hs.mode))
        let host = v.signingKey("host")
        let device = v.signingKey("device")
        let (hostID, deviceID) = (KeyID(publicKey: host.publicKey), KeyID(publicKey: device.publicKey))
        let eD = Ephemeral(key: try .init(rawRepresentation: hs.eD_secret), nonce: hs.nD)
        let eH = Ephemeral(key: try .init(rawRepresentation: hs.eH_secret), nonce: hs.nH)
        #expect(hs.nD.count == 32 && hs.nH.count == 32)

        // Device side: M1 is deterministic; M2 comes from the vector.
        let d = DeviceHandshake.start(mode: mode, hostKey: host.publicKey, deviceID: deviceID, ephemeral: eD)
        let m1 = d.m1
        #expect(m1 == hs.m1)
        let peeked = try HostHandshake.peek(m1: m1)
        #expect(peeked.mode == mode && peeked.deviceID == deviceID)
        let auth: DeviceAuth = mode == .device ? .key(device) : .ticket(try #require(hs.ticket))
        let (m3, dc) = try d.finish(m2: hs.m2, auth: auth)

        // The transcript, recomputed independently of the handshake code.
        let m2 = [UInt8](hs.m2)
        let (eHPub, sigH) = (Data(m2[1..<66]), Data(m2[98..<162]))
        #expect(eHPub == eH.key.publicKey.x963Representation)
        #expect(Data(m2[66..<98]) == hs.nH)
        let th2 = Data(SHA256.hash(data: Data("denrei-hs/1".utf8) + [hs.mode] + hostID.bytes + deviceID.bytes
            + eD.key.publicKey.x963Representation + hs.nD + eHPub + hs.nH))
        #expect(th2 == hs.th2)
        try host.publicKey.verify(sigH, over: th2)
        #expect(Data(SHA256.hash(data: th2 + sigH)) == hs.th3)
        let shared = try eD.key.sharedSecretFromKeyAgreement(with: eH.key.publicKey).withUnsafeBytes { Data($0) }
        #expect(shared == hs.ecdh)
        let keys = ChannelKeys(shared: shared, th3: hs.th3)
        #expect(keys.d2h.withUnsafeBytes { Data($0) } == hs.k_d2h)
        #expect(keys.h2d.withUnsafeBytes { Data($0) } == hs.k_h2d)
        #expect(keys.channelID == hs.channel_id)
        #expect(keys.resume == hs.resume)

        // M3: the pairing MAC is deterministic; a signature is verified, not compared.
        if mode == .pairing {
            #expect(m3 == hs.m3)
        } else {
            #expect(m3.count == 65 && m3.first == Handshake.typeM3)
            try device.publicKey.verify(m3.dropFirst(), over: hs.th3)
            try device.publicKey.verify(hs.m3.dropFirst(), over: hs.th3)
        }
        #expect(dc.th3 == hs.th3)
        #expect(dc.channelID == hs.channel_id)
        #expect(dc.resume == hs.resume)
        #expect(dc.fingerprint == hs.fingerprint)

        // Host side, signing with the vector's sigH so its M2 matches byte for byte.
        let fixed = FixedSigner(publicKey: host.publicKey, signature: sigH)
        let h = try HostHandshake.respond(hostKey: fixed, m1: hs.m1, ephemeral: eH)
        #expect(h.m2 == hs.m2)
        let check: HostCheck = mode == .device ? .key(device.publicKey) : .ticket(hs.ticket!)
        let hc = try h.finish(m3: hs.m3, check: check)
        #expect(hc.channelID == hs.channel_id && hc.th3 == hs.th3 && hc.resume == hs.resume)
        // Our own M3 is accepted too (a fresh host state: `finish` consumed the first).
        let again = try HostHandshake.respond(hostKey: fixed, m1: hs.m1, ephemeral: eH)
        let ourM3Channel = try again.finish(m3: m3, check: check)
        #expect(ourM3Channel.channelID == hs.channel_id)

        if let rejected = hs.rejected {
            try self.rejected(rejected, hs: hs, mode: mode, auth: auth, eD: eD, fresh: ourM3Channel)
        }

        // A real host signature differs, but still matches the vector's other bytes.
        let randomM2 = try HostHandshake.respond(hostKey: host, m1: hs.m1, ephemeral: eH).m2
        #expect(randomM2.prefix(98) == hs.m2.prefix(98))

        // Records in both directions: AES-GCM is deterministic for a given key and nonce.
        for r in hs.records {
            let (from, to) = r.dir == "d2h" ? (dc, hc) : (hc, dc)
            #expect(try from.seal(r.plaintext) == r.record)
            #expect(try to.open(r.record) == r.plaintext)
            let bytes = [UInt8](r.record)
            #expect(UInt64(bigEndianBytes: bytes[1..<9]) == r.seq)
            #expect(UInt64(bigEndianBytes: bytes[9..<17]) == r.ack)
        }
        #expect(dc.peerAck == 2)
        #expect(hc.peerAck == 1)

        if mode == .device {
            try resumption(try #require(hs.resumption), dc: dc, hc: hc, deviceID: deviceID)
        } else {
            #expect(hs.resumption == nil)
        }

        if mode == .pairing {
            let ticket = try #require(hs.ticket)
            #expect(LocalTags.pairing(ticket: ticket) == hs.pairing_tag)
            try PairingProof.verify(
                try #require(hs.pairing_proof), deviceID: deviceID, deviceKey: device.publicKey, th3: hs.th3)
            let proof = try PairingProof.make(signer: device, th3: dc.th3)
            try PairingProof.verify(proof, deviceID: deviceID, deviceKey: device.publicKey, th3: hc.th3)
            #expect(throws: DenreiError.badSignature) {
                try PairingProof.verify(proof, deviceID: hostID, deviceKey: host.publicKey, th3: hc.th3)
            }
        }
    }

    /// What the device must accept or refuse in place of M2, keys every receiver refuses, and
    /// a record reflected to the host.
    func rejected(
        _ r: Vectors.Rejected, hs: Vectors.Handshake, mode: HandshakeMode, auth: DeviceAuth, eD: Ephemeral,
        fresh hostChannel: Channel
    ) throws {
        let host = v.signingKey("host")
        let deviceID = KeyID(publicKey: v.signingKey("device").publicKey)
        func device() -> DeviceHandshake {
            DeviceHandshake.start(mode: mode, hostKey: host.publicKey, deviceID: deviceID, ephemeral: eD)
        }
        // The other `s` verifies, and gives the same TH3: the transcript takes the low one.
        #expect(!r.accept.isEmpty)
        for a in r.accept {
            #expect(a.m2.prefix(130) == hs.m2.prefix(130) && a.m2 != hs.m2, "\(a.why)")
            let (_, channel) = try device().finish(m2: a.m2, auth: auth)
            #expect(channel.th3 == a.th3 && a.th3 == hs.th3, "\(a.why)")
            #expect(Handshake.lowS(Data(a.m2.suffix(64))) == Data(hs.m2.suffix(64)))
        }
        #expect(!r.reject.bad_eH.isEmpty)
        for bad in r.reject.bad_eH {
            #expect(throws: DenreiError.self, "\(bad.why)") { try device().finish(m2: bad.m2, auth: auth) }
        }
        #expect(r.reject.changed_m1.map(\.field).sorted() == ["device_id", "mode", "nD"])
        for changed in r.reject.changed_m1 {
            #expect(changed.m1 != hs.m1)
            #expect(throws: DenreiError.badSignature, "\(changed.field)") {
                try device().finish(m2: changed.m2, auth: auth)
            }
        }
        #expect(throws: DenreiError.badSignature) { try device().finish(m2: r.reject.other_host, auth: auth) }

        #expect(!r.invalid_keys.isEmpty)
        for k in r.invalid_keys {
            #expect(throws: DenreiError.encoding("public key"), "\(k.why)") { try P256.Signing.PublicKey(sec1: k.key) }
            #expect(throws: DenreiError.encoding("public key"), "\(k.why)") {
                try P256.KeyAgreement.PublicKey(sec1: k.key)
            }
            #expect(throws: DenreiError.malformed("ephemeral key"), "\(k.why)") {
                try Handshake.ecdh(P256.KeyAgreement.PrivateKey(), k.key)
            }
        }

        // The host's own first record, given back to it as the device's: it can't be
        // authenticated, and closes only the transport.
        let first = try #require(hs.records.first { $0.dir == "h2d" && $0.seq == 0 })
        #expect(r.reflected_h2d.record == first.record)
        do {
            _ = try hostChannel.open(r.reflected_h2d.record)
            Issue.record("a reflected record opened")
        } catch {
            #expect(Channel.isUnauthenticated(error) && Channel.closesTransport(error))
        }
    }

    /// A record in each direction is lost with the transport, and the channel resumes on
    /// another: R1 to R4, the records each side sends again, and a gap after it.
    func resumption(_ r: Vectors.Resumption, dc: Channel, hc: Channel, deviceID: KeyID) throws {
        #expect(r.lost.map(\.dir) == ["d2h", "h2d"])
        #expect(try dc.seal(r.lost[0].plaintext) == r.lost[0].record)
        #expect(try hc.seal(r.lost[1].plaintext) == r.lost[1].record)

        let d = DeviceResume.start(dc, deviceID: deviceID, nD: r.nD)
        #expect(d.r1 == r.r1)
        let peeked = try HostResume.peek(r1: d.r1)
        #expect(peeked.deviceID == deviceID && peeked.channelID == dc.channelID)
        let h = try HostResume.respond(hc, r1: d.r1, nH: r.nH)
        #expect(h.r2 == r.r2)
        let (r3, nextH, confirm) = try d.finish(dc, r2: r.r2)
        #expect(r3 == r.r3 && nextH == r.next_h)
        let (nextD, r4) = try h.finish(hc, r3: r.r3)
        #expect(r4 == r.r4 && nextD == r.next_d)
        try confirm.check(dc, r4: r.r4)

        // The transcript and the MACs, recomputed independently of the resumption code.
        let tr2 = Data(SHA256.hash(data: Data("denrei-resume/1".utf8) + deviceID.bytes + dc.channelID + r.nD + r.nH
            + withUnsafeBytes(of: r.next_h.bigEndian) { Data($0) }))
        #expect(tr2 == r.tr2)
        func mac(_ label: String, _ parts: Data...) -> Data {
            Data(HMAC<SHA256>.authenticationCode(
                for: Data(label.utf8) + parts.reduce(Data(), +), using: SymmetricKey(data: dc.resume)))
        }
        let nextDBytes = withUnsafeBytes(of: r.next_d.bigEndian) { Data($0) }
        #expect(mac("denrei/1 resume host", tr2) == r.macH && r.r2.suffix(32) == r.macH)
        #expect(mac("denrei/1 resume device", tr2, nextDBytes) == r.macD && r.r3.suffix(32) == r.macD)
        #expect(mac("denrei/1 resume done", tr2, nextDBytes) == r.macA && r.r4.suffix(32) == r.macA)

        // Each side sends again, byte for byte, what the other is missing.
        let againD = try dc.resend(from: nextH)
        let againH = try hc.resend(from: nextD)
        #expect(againD == r.resent_d2h && againH == r.resent_h2d)
        #expect(try hc.open(againD[0]) == r.lost[0].plaintext)
        #expect(try dc.open(againH[0]) == r.lost[1].plaintext)
        // A duplicate is dropped unread.
        #expect(try hc.open(againD[0]) == nil)

        // A record after a gap: authenticated or changed, it closes only the transport (the
        // records before it were lost with one, and a resumption sends them again).
        _ = try dc.seal(Data("skipped".utf8))
        #expect(try dc.seal(Data("after a gap".utf8)) == r.gap_d2h.record)
        #expect(r.gap_d2h.expect == "gap" && r.forged_gap_d2h.expect == "unauthenticated")
        #expect(r.gap_d2h.closes == "transport" && r.forged_gap_d2h.closes == "transport")
        #expect(throws: DenreiError.crypto) { try hc.open(r.forged_gap_d2h.record) }
        #expect(Channel.isUnauthenticated(.crypto) && Channel.closesTransport(.crypto))
        #expect(throws: DenreiError.outOfOrder) { try hc.open(r.gap_d2h.record) }
        #expect(!Channel.isUnauthenticated(.outOfOrder) && Channel.closesTransport(.outOfOrder))

        // A wrong macH keeps the channel; an R2 asking for records never sent ends it; a
        // changed R4 isn't the host's.
        var badR2 = r.r2
        badR2[badR2.index(before: badR2.endIndex)] ^= 1
        #expect(throws: DenreiError.badSignature) {
            try DeviceResume.start(dc, deviceID: deviceID, nD: r.nD).finish(dc, r2: badR2)
        }
        let ahead = dc.nextSeq + 1
        let aheadTR2 = Resumption.tr2(deviceID: deviceID, channelID: dc.channelID, nD: r.nD, nH: r.nH, nextH: ahead)
        let aheadR2 = Data([Resumption.typeR2]) + r.nH + withUnsafeBytes(of: ahead.bigEndian) { Data($0) }
            + mac("denrei/1 resume host", aheadTR2)
        #expect(throws: DenreiError.resumePoint) {
            try DeviceResume.start(dc, deviceID: deviceID, nD: r.nD).finish(dc, r2: aheadR2)
        }
        #expect(throws: DenreiError.aborted("unknown channel")) {
            try DeviceResume.start(dc, deviceID: deviceID, nD: r.nD).finish(dc, r2: Handshake.abort(reason: "unknown channel"))
        }
        var badR4 = r.r4
        badR4[badR4.index(before: badR4.endIndex)] ^= 1
        #expect(throws: DenreiError.badSignature) { try confirm.check(dc, r4: badR4) }
        #expect(throws: DenreiError.resumePoint) { try dc.resend(from: dc.nextSeq + 1) }
    }

    @Test func sealedVectorsOpen() throws {
        let host = v.signingKey("host")
        let device = v.signingKey("device")
        let (hostID, deviceID) = (KeyID(publicKey: host.publicKey), KeyID(publicKey: device.publicKey))
        for s in v.sealed {
            let kind: Sealed.Kind = s.kind == "command" ? .command : .push
            let sender = s.sender == "device" ? device : host
            let other = s.sender == "device" ? host : device
            let recipient = try P256.KeyAgreement.PrivateKey(rawRepresentation: s.recipient_box_secret)
            #expect(recipient.publicKey.x963Representation == s.recipient_box_public)
            #expect(Sealed.info(kind, hostID: hostID, deviceID: deviceID) == s.info)
            let opened = try Sealed.open(
                kind, hostID: hostID, deviceID: deviceID, sender: sender.publicKey, recipient: recipient,
                sealed: s.sealed)
            #expect(opened == s.payload)

            // Bound to the ids, the kind and the sender.
            #expect(throws: DenreiError.self) {
                try Sealed.open(kind, hostID: deviceID, deviceID: hostID, sender: sender.publicKey,
                                recipient: recipient, sealed: s.sealed)
            }
            let otherKind: Sealed.Kind = kind == .command ? .push : .command
            #expect(throws: DenreiError.self) {
                try Sealed.open(otherKind, hostID: hostID, deviceID: deviceID, sender: other.publicKey,
                                recipient: recipient, sealed: s.sealed)
            }
            #expect(throws: DenreiError.badSignature) {
                try Sealed.open(kind, hostID: hostID, deviceID: deviceID, sender: other.publicKey,
                                recipient: recipient, sealed: s.sealed)
            }
            var tampered = s.sealed
            tampered[tampered.count - 1] ^= 1
            #expect(throws: DenreiError.crypto) {
                try Sealed.open(kind, hostID: hostID, deviceID: deviceID, sender: sender.publicKey,
                                recipient: recipient, sealed: tampered)
            }
            // `enc` is an uncompressed point: a hybrid prefix is refused before anything else.
            var hybrid = s.sealed
            hybrid[hybrid.startIndex] = 0x06
            #expect(throws: DenreiError.malformed("enc")) {
                try Sealed.open(kind, hostID: hostID, deviceID: deviceID, sender: sender.publicKey,
                                recipient: recipient, sealed: hybrid)
            }

            // Our own sealing opens the same way.
            let resealed = try Sealed.seal(
                kind, hostID: hostID, deviceID: deviceID, signer: sender, recipient: recipient.publicKey,
                payload: s.payload)
            #expect(try Sealed.open(kind, hostID: hostID, deviceID: deviceID, sender: sender.publicKey,
                                    recipient: recipient, sealed: resealed) == s.payload)
        }
    }

    @Test func localPath() throws {
        let l = v.local
        for t in l.tags {
            #expect(LocalTags.discovery(key: l.discovery_key, day: t.day) == t.tag)
        }
        #expect(LocalFrame.maxPayload == l.max_frame)
        for f in l.frames {
            #expect(try LocalFrame.encode(f.payload) == f.frame)
            #expect(try LocalFrame.length(header: f.frame.prefix(4)) == f.payload.count)
        }
        for bad in l.invalid_headers {
            #expect(throws: DenreiError.tooLarge) { try LocalFrame.length(header: bad) }
        }
    }

    @Test func fingerprintWordsMatchTheProtocolFile() throws {
        let text = try String(contentsOf: Vectors.repoRoot.appending(path: "protocol/fingerprint-words.txt"), encoding: .utf8)
        let words = text.split(separator: "\n").map(String.init)
        #expect(words.count == 256)
        #expect(fingerprintWords == words)
    }

    // MARK: Messages

    /// The vector `name`, as JSON.
    private func message(_ name: String) throws -> Data {
        try JSONEncoder().encode(try #require(v.messages[name], "no message vector \(name)"))
    }

    /// `op` as this package sends it, as the vectors' commands are (id "7", their command id
    /// and time), against vector `name`, whatever the order of its keys.
    private func expectCommand(_ op: Command.Op, _ name: String) throws {
        let command = Command(
            op, id: "7", commandID: "0193b2c4-0000-7000-8000-000000000001",
            sentAt: Date(timeIntervalSince1970: 1_765_700_000.123))
        let sent = try JSONSerialization.jsonObject(with: JSONEncoder().encode(command)) as? NSDictionary
        let vector = try JSONSerialization.jsonObject(with: message(name)) as? NSDictionary
        #expect(sent == vector, "\(name)")
    }

    @Test func filesAReplyNames() throws {
        guard case .event(let event) = try ServerMessage(json: message("message_assistant_files")),
              case .messageAssistant(true, _, let files) = event.body
        else { Issue.record("message_assistant_files"); return }
        #expect(files == [
            NamedFile(path: "/Users/u/src/my-repo/reports/november.html", mime: "text/html", bytes: 6120),
            NamedFile(path: "/Users/u/src/my-repo/reports/chart.png", mime: "image/png", bytes: 240_000),
        ])
        #expect(files.map(\.kind) == [.page, .image] && files.map(\.name) == ["november.html", "chart.png"])
        let get = Command.Op.fileGet(session: event.s, seq: event.seq, path: files[0].path, asset: "img/logo.svg", offset: 131_072)
        try expectCommand(get, "file_get")
        #expect(get.channelOnly && Command.channelOnlyOps.contains("file.get"))
    }

    @Test func launchCommandsWithSettings() throws {
        try expectCommand(
            .launchStart(
                agent: .claude, path: "/Users/u/src/my-repo", prompt: "write the release notes",
                settings: LaunchSettings(model: "opus", effort: "high", mode: "plan")),
            "launch_start")
        try expectCommand(.launchStart(agent: .codex, path: "/Users/u/src/my-repo", worktree: true), "launch_start_defaults")
        try expectCommand(
            .launchStart(
                agent: .claude, path: "/Users/u/src/my-repo", prompt: "now the changelog",
                resume: "b3372839-fda9-47d8-b7f2-3e6aa5b5761c",
                takeOver: TakeOver(hold: "q3ZkX0pXb1mY2tq0b1cJ5g", whenIdle: true)),
            "launch_start_resume")
        try expectCommand(
            .launchStart(
                agent: .codex, path: "/Users/u/src/my-repo", prompt: "now the changelog",
                settings: LaunchSettings(mode: "manual"), resume: "019b2c4d-0000-7000-8000-000000000002", copy: true),
            "launch_start_copy")
        try expectCommand(
            .launchStart(
                agent: .claude, path: "/Users/u/src/my-repo", resume: "b3372839-fda9-47d8-b7f2-3e6aa5b5761c", read: true),
            "launch_start_read")
        try expectCommand(
            .launchHistory(
                agent: .codex, path: "/Users/u/src/my-repo",
                cursor: "1797898867|019b2c4d-0000-7000-8000-000000000002"),
            "launch_history")
        #expect(Command.Op.launchHistory(agent: .claude, path: "/x").channelOnly)
        #expect(Command.channelOnlyOps.contains("launch.history"))
        try expectCommand(
            .launchSettings(
                session: "codex:019b2c4d-0000-7000-8000-000000000002",
                settings: LaunchSettings(model: "gpt-5.2-codex", effort: "xhigh")),
            "launch_settings")
        try expectCommand(
            .launchSettings(
                session: "codex:019b2c4d-0000-7000-8000-000000000002",
                settings: LaunchSettings(model: "gpt-5.2-codex", mode: "auto")),
            "launch_settings_codex_mode")
        try expectCommand(
            .launchSettings(
                session: "claude:019b2c4d-0000-7000-8000-000000000002",
                settings: LaunchSettings(model: "opus", effort: "high", mode: "plan"), keep: [.effort, .mode]),
            "launch_settings_keep")
    }

    @Test func launchDefaults() throws {
        try expectCommand(.launchDefaults(agent: .claude, path: "/Users/u/src/my-repo"), "launch_defaults")
        try expectCommand(.launchDefaults(agent: .codex, path: nil), "launch_defaults_anywhere")
        #expect(Command.Op.launchDefaults(agent: .codex, path: nil).channelOnly && Command.channelOnlyOps.contains("launch.defaults"))
        // What isn't a value denrei takes is left out.
        let data = try JSONDecoder().decode(JSONValue.self, from: Data(
            #"{"defaults": {"model": "claude-opus-5-6", "effort": "Not this", "mode": "auto"}}"#.utf8))
        #expect(LaunchSettings.defaults(data: data) == LaunchSettings(model: "claude-opus-5-6", mode: "auto"))
        #expect(LaunchSettings.defaults(data: nil) == LaunchSettings())
        guard case .event(let event) = try ServerMessage(json: message("session_defaults")), case .sessionUpdated(let s) = event.body
        else { Issue.record("session_defaults isn't a session.updated event"); return }
        #expect(s.launchRuns == LaunchSettings(model: "claude-opus-5-6", effort: "high", mode: "auto"))
    }

    @Test func launchModels() throws {
        try expectCommand(.launchModels(agent: .codex), "launch_models")
        guard case .result(let result) = try ServerMessage(json: message("launch_models_result"))
        else { Issue.record("launch_models_result isn't a result"); return }
        #expect(result.ok && result.id == "7" && result.commandID == "0193b2c4-0000-7000-8000-000000000001")
        #expect(AgentModel.list(data: result.data) == [
            AgentModel(model: "gpt-5.2-codex", name: "GPT-5.2-Codex", defaultEffort: "medium",
                       efforts: ["low", "medium", "high", "xhigh", "persistent"]),
            AgentModel(model: "gpt-5.2", name: "GPT-5.2", efforts: ["low", "high"]),
            AgentModel(model: "gpt-5.2-mini", name: "GPT-5.2-Mini", efforts: []),
        ])
        #expect(LaunchSettings.permissionModes(data: result.data, agent: .codex) == ["manual", "plan", "auto"])
        guard case .result(let claude) = try ServerMessage(json: message("launch_models_claude_result"))
        else { Issue.record("launch_models_claude_result isn't a result"); return }
        #expect(AgentModel.list(data: claude.data) == [
            AgentModel(model: "claude-opus-5-5", name: "Opus 5.5", efforts: ["low", "medium", "high", "xhigh", "max"]),
        ])
        #expect(LaunchSettings.permissionModes(data: claude.data, agent: .claude)
            == ["manual", "acceptEdits", "plan", "auto", "dontAsk"])
        guard case .result(let marked) = try ServerMessage(json: message("launch_models_claude_default_result"))
        else { Issue.record("launch_models_claude_default_result isn't a result"); return }
        let models = AgentModel.list(data: marked.data)
        #expect(models == [
            AgentModel(model: "claude-opus-5-5", name: "Opus 5.5", efforts: ["low", "high"], isDefault: true),
            AgentModel(model: "claude-sonnet-5-5", name: "Sonnet 5.5", efforts: ["low"], isOlder: true),
        ])
        #expect(AgentModel.defaultModel(in: models)?.model == "claude-opus-5-5")
        // Without the list (an older Mac): Claude Code's own, none for Codex.
        #expect(LaunchSettings.permissionModes(data: marked.data, agent: .claude) == LaunchSettings.modes(.claude))
        #expect(LaunchSettings.permissionModes(data: marked.data, agent: .codex).isEmpty)
        #expect(LaunchSettings.permissionModes(
            data: .object(["permission_modes": .array([.string("auto"), .string("bypassPermissions"), .string("--x"), .string("auto")])]),
            agent: .codex) == ["auto"])
    }

    @Test func subagentLog() throws {
        guard case .result(let result) = try ServerMessage(json: message("task_log_result")),
              let page = SubagentLog.Page(data: result.data)
        else { Issue.record("not a log"); return }
        #expect(page.earlier && page.gap && page.state == .running)
        #expect(page.items.map(\.id) == ["0.0", "812.0", "1024.0", "1390.0"])
        #expect(page.items[0].at == Date(timeIntervalSince1970: 1_765_700_000))
        #expect(page.items[0].content == .prompt("Find who parses dates"))
        #expect(page.items[2].content == .text("`date.rs` does."))
        guard case .tool(let edit) = page.items[1].content, case .tool(let bash) = page.items[3].content
        else { Issue.record("not tools"); return }
        #expect(edit.name == "Edit" && edit.ok == true && edit.excerpt == "updated" && edit.diff?.contains("+b") == true)
        #expect(bash.open && bash.ok == nil && bash.input == .object(["command": .string("cargo test date")]))
    }

    @Test func backgroundTasks() throws {
        let s = "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c"
        let codex = "codex:019b2c4d-0000-7000-8000-000000000002"
        try expectCommand(.tasksList(session: s), "tasks_list")
        try expectCommand(.taskOutput(session: s, task: "b6u4pbyg1"), "task_output")
        try expectCommand(.taskLog(session: s, task: "a5e462e0472933f12", page: .latest(after: "1024.0")), "task_log")
        try expectCommand(.taskLog(session: s, task: "a5e462e0472933f12", page: .before("1024.0")), "task_log_before")
        try expectCommand(.taskStop(session: codex, task: "exec-1", mac: true), "task_stop")
        try expectCommand(.taskStop(session: codex), "task_stop_all")
        try expectCommand(.scheduleCancel(session: s, task: "402d7b4d"), "schedule_cancel")
        guard case .result(let list) = try ServerMessage(json: message("tasks_list_result")),
              case .result(let output) = try ServerMessage(json: message("task_output_result"))
        else { Issue.record("not results"); return }
        func at(_ s: TimeInterval) -> Date { Date(timeIntervalSince1970: 1_765_700_000 + s) }
        #expect(SessionTask.list(data: list.data) == [
            SessionTask(id: "b6u4pbyg1", kind: .command, state: .running, title: "Start the dev server",
                        command: "npm run dev", startedAt: at(0), canStop: true),
            SessionTask(id: "a5e462e0472933f12", kind: .subagent, state: .running, title: "Find the parser",
                        startedAt: at(0), canStop: true, calls: 12, tool: "Grep"),
            SessionTask(id: "exec-1", kind: .command, state: .running, title: "make watch", by: .mac, canStop: true),
            SessionTask(id: "402d7b4d", kind: .schedule, state: .scheduled, title: "Check the build", nextAt: at(3600),
                        recurring: true, cancel: .ask),
            SessionTask(id: "ac5e462e0472933f1", kind: .subagent, state: .stopped, title: "Look around", agentType: "Explore",
                        startedAt: at(-1000), endedAt: at(-940)),
            SessionTask(id: "bhxvyhm81", kind: .command, state: .failed, title: "Run all tests", exit: 101),
        ])
        #expect(SessionTaskOutput(data: output.data) == SessionTaskOutput(text: "listening on 3000", truncated: true))
        #expect(SessionTaskOutput(data: list.data) == nil)
        // What a newer Mac adds reads plainly, and what can't be read is left out.
        let newer = JSONValue.object(["tasks": .array([
            .object(["id": .string("a"), "kind": .string("monitor"), "state": .string("paused"), "by": .string("someone")]),
            .object(["kind": .string("shell")]),
        ])])
        #expect(SessionTask.list(data: newer) == [SessionTask(id: "a", kind: .other, state: .ended, by: .unsure)])
    }

    @Test func slashCommands() throws {
        let s = "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c"
        try expectCommand(.commandsList(session: s), "commands_list")
        guard case .result(let list) = try ServerMessage(json: message("commands_list_result"))
        else { Issue.record("commands_list_result isn't a result"); return }
        #expect(SlashCommand.list(data: list.data) == [
            SlashCommand(
                name: "compact", description: "Free up context by summarizing the conversation so far",
                hint: "<optional custom summarization instructions>", kind: "builtin", run: .daemon),
            SlashCommand(
                name: "model", description: "Set the AI model for Claude Code", hint: "<model>", kind: "builtin", run: .none,
                why: "launched_only"),
            SlashCommand(
                name: "hello", description: "Say hello to someone", hint: "<name>", kind: "custom", source: "project",
                run: .agent),
            SlashCommand(name: "sub:deep", kind: "custom", source: "plugin:tools", run: .none, why: "user_only"),
        ])
        #expect(SlashCommand.freshAt(data: list.data) == 1_765_700_000_100)

        try expectCommand(
            .promptCommand(session: s, agent: .claude, command: PromptCommand(name: "hello", args: "Carol")),
            "prompt_send_command")
        try expectCommand(
            .promptCommand(
                session: "codex:019b2c4d-0000-7000-8000-000000000002", agent: .codex,
                command: PromptCommand(name: "cgreet", args: "Frank")),
            "prompt_send_command_codex")
        guard case .event(let user) = try ServerMessage(json: message("message_user_command")),
              case let .messageUser(origin, _, commandID, text, _) = user.body
        else { Issue.record("message_user_command isn't a message.user event"); return }
        #expect(origin == .device && commandID == "0193b2c4-0000-7000-8000-000000000001" && text == "/hello Carol")
        #expect(user.command == PromptCommand(name: "hello", args: "Carol"))

        try expectCommand(.sessionCommand(session: s, name: "compact", args: "keep the API decisions"), "session_command")
        try expectCommand(.sessionClose(session: "codex:019b2c4d-0000-7000-8000-000000000002"), "session_close")
        try expectCommand(
            .sessionRelease(session: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c", interrupt: true), "session_release")
        let hold = "q3ZkX0pXb1mY2tq0b1cJ5g"
        try expectCommand(.sessionTakeOver(session: s, TakeOver(hold: hold, interrupt: true)), "session_take_over")
        try expectCommand(.sessionTakeOver(session: s, TakeOver(hold: hold, whenIdle: true)), "session_take_over_when_idle")
        #expect(Command.Op.sessionTakeOver(session: s, TakeOver(hold: hold)).channelOnly)
        guard case .result(let refused) = try ServerMessage(json: message("session_close_refused"))
        else { Issue.record("session_close_refused isn't a result"); return }
        #expect(!refused.ok && refused.code == "launch_active")
        #expect(refused.message?.userText == "it runs as launched from a device; end it instead")
        guard case .result(let ran) = try ServerMessage(json: message("session_command_result"))
        else { Issue.record("session_command_result isn't a result"); return }
        #expect(ran.ok && ran.message?.userText == "compacting")
        guard case .event(let output) = try ServerMessage(json: message("command_output"))
        else { Issue.record("command_output isn't an event"); return }
        guard case .commandOutput(let said) = output.body else { Issue.record("command.output has no body"); return }
        #expect(said == CommandOutput(
            commandID: "0193b2c4-0000-7000-8000-000000000002", name: "context",
            text: "## Context Usage\n\n**Model:** claude-opus-5-5  \n**Tokens:** 27.7k / 200k (14%)"))
        #expect(!said.isDiff)
        #expect(output.command == nil)
        guard case .event(let diffed) = try ServerMessage(json: message("command_output_diff")),
              case .commandOutput(let diff) = diffed.body
        else { Issue.record("command_output_diff isn't command.output"); return }
        #expect(diff == CommandOutput(
            commandID: "0193b2c4-0000-7000-8000-000000000003", name: "diff",
            text: "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1,2 @@\n hello\n+world\n", format: "diff"))
        #expect(diff.isDiff)
        guard case .event(let asked) = try ServerMessage(json: message("command_output_btw")),
              case .commandOutput(let btw) = asked.body
        else { Issue.record("command_output_btw isn't command.output"); return }
        #expect(btw == CommandOutput(
            commandID: "0193b2c4-0000-7000-8000-000000000004", name: "btw", args: "which file holds the config?",
            text: "`daemon/crates/denrei-daemon/src/config.rs`."))
        let codex = "codex:019b2c4d-0000-7000-8000-000000000002", side = "5f0c1a3e-0000-4000-8000-000000000001"
        let sideCommand = "0193b2c4-0000-7000-8000-000000000005"
        try expectCommand(.promptCancel(session: codex, prompt: sideCommand), "prompt_cancel")
        try expectCommand(.sideAsk(session: codex, side: side, text: "which test covers this?"), "side_ask")
        try expectCommand(.sideCancel(session: codex, side: side, asked: sideCommand), "side_cancel")
        try expectCommand(.sideClear(session: codex, side: side), "side_clear")
        func sideUpdate(_ name: String) throws -> SideUpdate? {
            guard case .event(let e) = try ServerMessage(json: message(name)), case .sideUpdated(let u) = e.body,
                  u.side == side, u.commandID == sideCommand else { return nil }
            return u
        }
        let sideAsking = try sideUpdate("side_asking"), sideAnswered = try sideUpdate("side_answered")
        #expect(sideAsking?.state == .asking && sideAsking?.question == "which test covers this?")
        #expect(sideAnswered?.state == .answered && sideAnswered?.answer == "`parses_dates` in `date.rs`.")
        let sideFailed = try sideUpdate("side_failed")
        #expect(sideFailed?.state == .failed && sideFailed?.reason?.code == "command_slow")
        #expect(try sideUpdate("side_cleared")?.state == .cleared)
        guard case .sidePartial(let partial) = try ServerMessage(json: message("side_partial"))
        else { Issue.record("side_partial isn't side.partial"); return }
        #expect(partial.s == codex && partial.side == side && partial.commandID == sideCommand)
        #expect(partial.text == "`parses_dates` in")
        guard case .welcome(let answers) = try ServerMessage(json: message("welcome_revisions")),
              case .welcome(let older) = try ServerMessage(json: message("welcome_local_only"))
        else { Issue.record("no welcome"); return }
        #expect(answers.host.sideChat && !older.host.sideChat)
        #expect(answers.host.promptCancel && !older.host.promptCancel)
        guard case .event(let compacted) = try ServerMessage(json: message("notice_compacted")),
              case let .notice(level, code, noticeText, launch, _) = compacted.body
        else { Issue.record("notice_compacted isn't a notice"); return }
        #expect(level == .info && code == "command.compacted" && launch == "k3v7q2xa")
        #expect(noticeText.userText == "Compacted the conversation: 27.7k → 6.8k tokens.")
        guard case .event(let compacting) = try ServerMessage(json: message("session_compacting")),
              case .sessionUpdated(let summary) = compacting.body
        else { Issue.record("session_compacting isn't a session.updated event"); return }
        #expect(summary.launchRestarting && summary.launchRestartReason == "compact")
    }

    @Test func aDeliveredInstructionNamesItsCommand() throws {
        guard case .event(let user) = try ServerMessage(json: message("message_user_device")),
              case let .messageUser(origin, device, commandID, text, attachments) = user.body
        else { Issue.record("message_user_device isn't a message.user event"); return }
        #expect(user.seq == 13 && origin == .device && device == "q4mzz3v5ud6wq7xqk2lnbfjpxm")
        #expect(commandID == "0193b2c4-0000-7000-8000-000000000001" && text == "run the tests" && attachments.isEmpty)
        guard case .event(let state) = try ServerMessage(json: message("prompt_delivered")),
              case let .promptState(stateCommand, promptState, reason, position) = state.body
        else { Issue.record("prompt_delivered isn't a prompt.state event"); return }
        #expect(stateCommand == commandID && promptState == .delivered && reason == nil && position == nil)
    }

    /// Each side tells by the same rule whether it speaks with a peer, and in which revision.
    @Test func revisionsFitAsTheDaemonsDo() throws {
        #expect(!v.revisions.isEmpty)
        for r in v.revisions {
            let fit = Revisions.fit(
                Revisions(rev: r.ours.rev, minRev: r.ours.minRev), Revisions(rev: r.peer.rev, minRev: r.peer.minRev))
            let expected: Revisions.Fit = switch r.fit {
            case .string("peer_too_old"): .peerTooOld
            case .string("peer_too_new"): .peerTooNew
            case .object(let o): if case .integer(let n)? = o["speaks"] { .speaks(n) } else { .speaks(-1) }
            default: .speaks(-1)
            }
            #expect(fit == expected, "\(r.ours) and \(r.peer)")
        }
    }

    /// The daemon's revisions in `welcome`, the app's in `hello`, and the daemon's refusal of
    /// an app too old for it, which the app reads as such.
    @Test func revisionsAreCarriedAndARefusalRead() throws {
        guard case .welcome(let w) = try ServerMessage(json: message("welcome_revisions"))
        else { Issue.record("welcome_revisions isn't a welcome"); return }
        #expect(w.revisions == Revisions.ours)
        let hello = try #require(try JSONSerialization.jsonObject(with: message("hello_revisions")) as? [String: Any])
        #expect(hello["rev"] as? Int64 == Revisions.current && hello["min_rev"] as? Int64 == Revisions.oldest)
        guard case .refused(let old) = try ServerMessage(json: message("refused_app_too_old"))
        else { Issue.record("refused_app_too_old isn't a refusal"); return }
        #expect(old.error == .outdated(.app) && old.revisions == Revisions.ours)
        guard case .refused(let new) = try ServerMessage(json: message("refused_mac_too_old"))
        else { Issue.record("refused_mac_too_old isn't a refusal"); return }
        #expect(new.error == .outdated(.mac(name: nil)))
    }

    /// A Mac that uses the local network only says so in `welcome`; one that doesn't say
    /// uses the internet too.
    @Test func aLocalOnlyMacIsRead() throws {
        guard case .welcome(let only) = try ServerMessage(json: message("welcome_local_only")),
              case .welcome(let both) = try ServerMessage(json: message("welcome_revisions"))
        else { Issue.record("not welcomes"); return }
        #expect(!only.host.internet && both.host.internet)
    }

    /// An instruction's first `queued` says what it is, and a call whose result was never read
    /// that it is lost.
    @Test func whatWaitsAndWhatWasLostIsRead() throws {
        guard case .event(let queued) = try ServerMessage(json: message("prompt_queued")),
              case let .promptState(_, state, reason, position) = queued.body
        else { Issue.record("prompt_queued isn't a prompt.state event"); return }
        #expect(state == .queued && position == 2 && reason?.code == "queued_at_mac")
        #expect(queued.queued?.text == "/review-pr 42" && queued.queued?.images == 1 && queued.queued?.partial == true)
        #expect(queued.command == PromptCommand(name: "review-pr", args: "42"))
        guard case .event(let lost) = try ServerMessage(json: message("tool_lost")),
              case .toolFinished("toolu_1", false, nil, nil) = lost.body
        else { Issue.record("tool_lost isn't a tool.finished event"); return }
        #expect(lost.lost && !queued.lost)
    }

    /// What the Mac writes for the user comes with its code, read into a `MacText`.
    @Test func textsCarryTheirCodes() throws {
        guard case .result(let queued) = try ServerMessage(json: message("result_queued"))
        else { Issue.record("result_queued isn't a result"); return }
        #expect(queued.ok && queued.message?.code == "queued_behind")
        #expect(queued.message?.userText == "queued; will be delivered when the current turn ends (2 in queue)")
        guard case .result(let refused) = try ServerMessage(json: message("result_refused"))
        else { Issue.record("result_refused isn't a result"); return }
        #expect(!refused.ok && refused.code == "queue_full" && refused.message?.code == "queue_full")
        guard case .event(let discarded) = try ServerMessage(json: message("prompt_discarded")),
              case let .promptState(_, state, reason?, _) = discarded.body
        else { Issue.record("prompt_discarded isn't a prompt.state event with a reason"); return }
        #expect(state == .discarded && reason.code == "rc_turned_off")
        #expect(reason.userText == "rc was turned off (ended from iPhone)")
        guard case .event(let disconnected) = try ServerMessage(json: message("session_disconnected")),
              case let .sessionDisconnected(by, why) = disconnected.body
        else { Issue.record("session_disconnected isn't a session.disconnected event"); return }
        #expect(by == .device && why.code == "ended_from" && why.english == "ended from iPhone")
        guard case .event(let notice) = try ServerMessage(json: message("notice_settings_failed")),
              case let .notice(_, code, text, launch, _) = notice.body
        else { Issue.record("notice_settings_failed isn't a notice"); return }
        #expect(code == "launch.settings_failed" && launch == "k3v7q2xa" && text.code == "claude_settings_stopped")
        #expect(text.userText == text.english)
        guard case .event(let failed) = try ServerMessage(json: message("launch_failed")),
              case .launchUpdated(let launch) = failed.body
        else { Issue.record("launch_failed isn't a launch.updated event"); return }
        #expect(launch.state == .failed && launch.reason?.code == "command_not_found")
        guard case .event(let approval) = try ServerMessage(json: message("approval_diff_unavailable")),
              case .approvalRequested(let request) = approval.body
        else { Issue.record("approval_diff_unavailable isn't an approval.requested event"); return }
        #expect(request.diffPartial && request.diffDetail != nil)
        #expect(MacText.diff(try #require(request.diff), detail: request.diffDetail) == "/Users/u/src/my-repo/.env: (diff not available)")
    }

    @Test func launchSettingsInEvents() throws {
        let set = LaunchSettings(model: "opus", effort: "high", mode: "plan")
        guard case .event(let updated) = try ServerMessage(json: message("launch_updated")),
              case .launchUpdated(let launch) = updated.body
        else { Issue.record("launch_updated isn't a launch.updated event"); return }
        #expect(updated.s == "" && updated.seq == 40 && updated.at == 1_765_700_000_789)
        #expect(launch.id == "k3v7q2xa" && launch.agent == .claude && launch.path == "/Users/u/src/my-repo")
        #expect(launch.state == .bound && launch.device == "iPhone" && !launch.worktree)
        #expect(launch.session == "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c")
        #expect(launch.attachHint == "claude --resume b3372839-fda9-47d8-b7f2-3e6aa5b5761c")
        #expect(launch.commandID == "0193b2c4-0000-7000-8000-000000000001")
        #expect(launch.settings == set)

        // What has a conversation at the Mac; an older Mac says nothing of it.
        guard case .event(let event) = try ServerMessage(json: message("session_at_mac")),
              case .sessionUpdated(let atMac) = event.body
        else { Issue.record("session_at_mac isn't a session.updated event"); return }
        #expect(atMac.launchHeld == "mac" && atMac.attachHint == nil)
        #expect(atMac.launchModel == "claude-opus-5-6")
        var terminal = AtMac(place: .terminal, state: .waiting, hold: "q3ZkX0pXb1mY2tq0b1cJ5g")
        terminal.remote = true
        terminal.since = Date(timeIntervalSince1970: 1_765_700_000)
        #expect(atMac.launchMac == terminal && terminal.working)
        // One the Mac can't close has no name to close it by.
        #expect(AtMac(.object(["place": .string("terminal"), "hold": .string("h")]))?.hold == nil)
        #expect(AtMac(.object(["place": .string("tablet"), "state": .string("asleep")]))
            == AtMac(place: .unknown, state: .unknown))
        #expect(AtMac(nil) == nil)
        // An app that has a Codex thread, which goes on in a copy.
        var app = AtMac(place: .codexApp, state: .busy)
        app.app = "ChatGPT"
        app.copy = true
        #expect(AtMac(.object([
            "place": .string("codex_app"), "state": .string("busy"), "app": .string("ChatGPT"), "copy": .bool(true),
        ])) == app)

        for (name, restarting) in [("session_defaults", false), ("session_restarting", true)] {
            guard case .event(let event) = try ServerMessage(json: message(name)),
                  case .sessionUpdated(let summary) = event.body
            else { Issue.record("\(name) isn't a session.updated event"); continue }
            #expect(event.seq == 12 && event.at == 1_765_700_000_456)
            #expect(summary.id == "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c" && summary.agent == .claude)
            #expect(summary.surface == .launched && summary.rc && summary.status == .active && summary.turn == .idle)
            #expect(summary.turnGen == 41 && !summary.aside)
            #expect(summary.synced && summary.queue == 1 && summary.lastSeq == 12)
            #expect(summary.launchID == "k3v7q2xa")
            #expect(summary.attachHint == "claude --resume b3372839-fda9-47d8-b7f2-3e6aa5b5761c")
            #expect(summary.launchHeld == (restarting ? "daemon" : "released"), "\(name)")
            #expect(summary.launchMac == nil, "\(name)")
            #expect(summary.launchRestarting == restarting, "\(name)")
            #expect(summary.launchRestartReason == (restarting ? "settings" : nil), "\(name)")
            #expect(summary.launchSettings == (restarting ? set : LaunchSettings()), "\(name)")
            #expect(summary.launchSettings.isDefault == !restarting)
            #expect(summary.background.isEmpty && summary.subagents.isEmpty && !summary.resumesByItself)
            #expect(summary.title == "write the release notes" && summary.label == nil)
        }

        guard case .event(let event) = try ServerMessage(json: message("session_running")),
              case .sessionUpdated(let running) = event.body
        else { Issue.record("session_running isn't a session.updated event"); return }
        #expect(running.surface == .terminal && running.turn == .awaitingApproval && running.launchID == nil)
        #expect(running.turnGen == 42 && running.aside && running.turnAtMac)
        #expect(running.title == nil)
        #expect(running.background == [
            BackgroundTask(
                id: "a1e745a84c9b23f96", kind: "subagent", description: "Look for the config loader",
                agentType: "Explore", by: "mac"),
            BackgroundTask(id: "b5k2x9", kind: "shell", description: "npm run dev"),
        ])
        #expect(running.subagents == [Subagent(id: "a1e745a84c9b23f96", agentType: "Explore")])
        #expect(running.resumesByItself)
    }
}
