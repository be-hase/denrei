// denrei-swift-dev: a terminal device client built on DenreiKit, for checking the Swift client
// against the daemon over the local path and through the relay.
//
//   denrei-swift-dev pair <link> --dir <dir> [--addr <host:port>] [--name <name>] [--decline]
//                    [--internet --gateway <url> [--rtc-config <json>]]
//       Pairs the device (with the keys kept in <dir>, or new ones). Prints the fingerprint
//       words as "Words: ..." and the Mac's name as "Mac: ..." once the daemon sends
//       pair.host, confirms them at once (pair.confirm ok:true), prints the outcome, and keeps
//       the identity in <dir>/device.json (mode 0600). With --decline, it cancels instead
//       (pair.confirm ok:false), prints "Cancelled." and exits. With --internet, it pairs over
//       the internet path only, as the app does when the pairing tag isn't on the network: it
//       sends a pair.offer through the relay under the link's grant, printing
//       {"t": "offer.sent"} for each request.
//   denrei-swift-dev connect --dir <dir> [--addr <host:port>] [--session <id>] [--raw]
//       Connects as the paired device and sends hello. Every message from the daemon is
//       printed as one JSON line. Each line read from stdin is sent as prompt.send to the
//       session given with --session, except for these, which launch sessions:
//         /candidates [--cursor <cursor>] <agent> [<query>]    launch.candidates
//         /launch [--worktree] [--attach <id,...>] <agent> <path> [<prompt>]
//                                                              launch.start
//         /end launch <id>   or   /end session <id>           session.end
//         /vocab session <id>   or   /vocab path <path>       vocab.get
//       and these, for images:
//         /attach <file>            prepares the image as the app does (oriented, at most
//                                   2048 px, JPEG or PNG, without metadata such as its
//                                   location), uploads it (attach.begin, attach.chunk,
//                                   attach.end) and prints "attached <id>", or
//                                   "attach failed: <code>: <message>"
//         /attach --raw <file> <mime>   uploads the file's bytes as they are
//         /attach --drop-after <n> <file> <mime>   as --raw, but once <n> chunks are taken
//                                   sends one more, prints "dropped" and exits at once (a
//                                   connection cut mid-chunk)
//       /attach prints "resuming at <bytes>" when attach.begin says the Mac has some already
//         /discard <id>             attach.discard
//         /get <id> <file>          downloads attachment <id> (attach.get), checks its
//                                   SHA-256, writes it to <file> and prints "got <id> <bytes>"
//         /send --attach <id,...> [<text>]   prompt.send with attachments to --session
//       and these, for channel resumption:
//         /drop                     lets the connection go without a word, as a broken one
//                                   does; the channel is kept
//         /resume                   resumes the channel on a new connection (to --addr, or
//                                   where the Mac was reached), without a handshake, and
//                                   prints {"resumed": "local"}; exits non-zero if refused
//       and this one, for unpairing:
//         /unpaired                 sends {"t": "unpaired"}: the device unpairs itself; the
//                                   daemon's unpaired.ack is printed as it comes
//       (a path, query, file or id has no spaces)
//       "/quit" or the end of stdin exits. Exits non-zero
//       when the connection ends otherwise (the daemon closes it, the device is revoked).
//       When the Mac removed the device, its unpaired comes in place of welcome: the device
//       prints {"t": "unpaired", "enrollment": N} and exits non-zero. The grant for the relay
//       that each welcome brings is kept.
//   denrei-swift-dev connect --internet --dir <dir> --gateway <url> [--rtc-config <json>]
//                    [--switch --addr <host:port>]
//       Connects as the paired device over the internet path only: sends an rtc.offer through
//       the relay under the host's grant, printing {"t": "offer.sent"} for each request.
//       Prints {"open": <candidate pair>} when the data channel opens, then the welcome, and
//       exits. --rtc-config is the denrei-rtc configuration as JSON ({"stun": [...],
//       "interfaces": [...]}, and the switches of a test build of denrei-rtc). With --switch,
//       it stays, printing every message, and takes these lines from stdin: /drop (lets the
//       transport go without a word), /resume local (to --addr) and /resume internet (on a
//       new data channel), which move the channel without a handshake and print
//       {"resumed": "local"} or {"resumed": "internet"}, and /quit.
//   denrei-swift-dev forget --dir <dir>
//       Forgets the paired host as the app's Forget does when it can't tell the Mac at once:
//       the host goes, and a pending unpairing of it is kept in <dir>/device.json, with what
//       finds the Mac on the local network (its discovery key and last address). Prints
//       {"forgotten": <host id>}.
//   denrei-swift-dev unpair --dir <dir> [--addr <host:port> | --internet --gateway <url>]
//       Delivers the pending unpairing, as the app does: on a channel opened only for it,
//       over the local path (the device handshake, hello, the welcome, then
//       {"t": "unpaired"}, and the Mac's unpaired.ack), or with --internet through the relay.
//       Prints {"t": "unpaired.ack"} once acknowledged, or {"gone": true} when the Mac no
//       longer holds the pairing, and drops the pending unpairing; exits non-zero, keeping
//       it, when the Mac can't be reached or doesn't answer.
//
// Without --addr, the daemon is found with Bonjour, as the app finds it.

import DenreiKit
import Foundation
import Network
import os
import Synchronization

setvbuf(stdout, nil, _IOLBF, 0)

/// `text` without control characters and bidirectional overrides, so that text from the
/// daemon (or whoever answered on the network) can't drive the terminal.
func printable(_ text: String) -> String {
    let bidi: ClosedRange<UInt32> = 0x202A...0x202E
    let isolates: ClosedRange<UInt32> = 0x2066...0x2069
    return String(String.UnicodeScalarView(text.unicodeScalars.filter {
        $0.properties.generalCategory != .control && !bidi.contains($0.value) && !isolates.contains($0.value)
    }))
}

func warn(_ message: String) {
    FileHandle.standardError.write(Data("denrei-swift-dev: \(printable(message))\n".utf8))
}

func fail(_ message: String) -> Never {
    warn(message)
    exit(1)
}

let usage = """
    usage: denrei-swift-dev pair <link> --dir <dir> [--addr <host:port>] [--name <name>] [--decline]
                            [--internet --gateway <url> [--rtc-config <json>]]
           denrei-swift-dev connect --dir <dir> [--addr <host:port>] [--session <id>] [--raw]
           denrei-swift-dev connect --internet --dir <dir> --gateway <url> [--rtc-config <json>]
                                    [--switch --addr <host:port>]
           denrei-swift-dev forget --dir <dir>
           denrei-swift-dev unpair --dir <dir> [--addr <host:port> | --internet --gateway <url>]
    """

/// The device, as kept in <dir>/device.json: its keys, and the host once paired.
struct Identity: Codable {
    static let file = "device.json"

    var name: String
    var keys: SoftwareDeviceKeys
    var host: PairedHost?
    /// A host forgotten here whose Mac hasn't acknowledged the unpairing yet.
    var forgotten: PairedHost?

    /// The device in `dir`, if there is one.
    static func stored(dir: String) -> Identity? {
        let path = (dir as NSString).appendingPathComponent(file)
        guard let data = FileManager.default.contents(atPath: path) else { return nil }
        do {
            return try JSONDecoder().decode(Identity.self, from: data)
        } catch {
            fail("cannot read \(path): \(error)")
        }
    }

    /// The paired device in `dir`.
    static func load(dir: String) -> Identity {
        guard let identity = stored(dir: dir), identity.host != nil else {
            fail("no paired device in \(dir); pair first with denrei-swift-dev pair <link> --dir \(dir)")
        }
        return identity
    }

    var paired: PairedHost { host! }

    /// Writes the file readable only by the user, replacing any earlier one at once.
    func save(dir: String) throws {
        try FileManager.default.createDirectory(
            atPath: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        let path = (dir as NSString).appendingPathComponent(Self.file)
        let tmp = path + ".tmp"
        unlink(tmp)
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        let data = try encoder.encode(self)
        let fd = open(tmp, O_WRONLY | O_CREAT | O_EXCL, 0o600)
        guard fd >= 0 else { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
        let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        try handle.write(contentsOf: data)
        try handle.synchronize()
        try handle.close()
        guard rename(tmp, path) == 0 else { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
    }
}

/// Positional arguments and `--name value` options.
func parse(_ args: ArraySlice<String>) -> (positional: [String], options: [String: String]) {
    var positional: [String] = []
    var options: [String: String] = [:]
    var rest = args
    while let arg = rest.popFirst() {
        if arg == "--internet" || arg == "--raw" || arg == "--switch" || arg == "--decline" {
            // --raw: messages are printed as they come in any case.
            options[String(arg.dropFirst(2))] = "true"
        } else if arg.hasPrefix("--") {
            guard let value = rest.popFirst() else { fail("\(arg) needs a value\n\(usage)") }
            options[String(arg.dropFirst(2))] = value
        } else {
            positional.append(arg)
        }
    }
    return (positional, options)
}

func pair(link text: String, dir: String, at endpoint: NWEndpoint?, name: String, decline: Bool) async {
    let link: PairingLink
    do { link = try PairingLink(text) } catch { fail("\(error)") }
    var identity = Identity.stored(dir: dir) ?? Identity(name: name, keys: SoftwareDeviceKeys())
    identity.name = name
    let keys = identity.keys
    do {
        let (device, model) = (keys.deviceKeys, "denrei-swift-dev")
        let pairing = if let endpoint {
            try await Pairing.start(link, keys: device, name: name, model: model, at: endpoint)
        } else {
            try await Pairing.start(link, keys: device, name: name, model: model)
        }
        let host = try await decide(pairing, decline: decline)
        try paired(host, identity: &identity, dir: dir)
        print(printable("Paired with \(host.name) as \(name)."))
    } catch {
        fail("\(error)")
    }
}

/// Shows the words and the Mac's name, confirms them (or, with `decline`, cancels and
/// exits), and waits for the outcome.
func decide(_ pairing: Pairing, decline: Bool) async throws(ConnectionError) -> PairedHost {
    print("Words: \(printable(pairing.words.joined(separator: " ")))")
    print("Mac: \(printable(pairing.hostName))")
    if decline {
        await pairing.cancel()
        print("Cancelled.")
        exit(0)
    }
    try await pairing.confirm()
    print("Waiting for confirmation at the Mac…")
    return try await pairing.outcome()
}

/// Keeps a host just paired.
func paired(_ new: PairedHost, identity: inout Identity, dir: String) throws {
    var host = new
    // Paired again with the same Mac: what the stored copy knows that is newer stays.
    if let stored = identity.host, stored.id == host.id { host = stored.pairedAgain(as: host) }
    identity.host = host
    try identity.save(dir: dir)
}

func connect(dir: String, at endpoint: NWEndpoint?, session target: String?) async {
    var identity = Identity.load(dir: dir)
    let connected: ChannelSession.Connected
    do {
        let (host, keys, hello) = (identity.paired, identity.keys.deviceKeys, Hello(app: .init(version: "dev")))
        connected = if let endpoint {
            try await ChannelSession.connect(to: host, keys: keys, hello: hello, at: endpoint)
        } else {
            try await ChannelSession.connect(to: host, keys: keys, hello: hello)
        }
    } catch .unpaired(let enrollment) {
        printJSON(["t": "unpaired", "enrollment": enrollment ?? 0])
        exit(1)
    } catch {
        fail("\(error)")
    }
    let session = connected.session

    /// Keeps the host details from `welcome` or `host`, and the address the host was reached
    /// at.
    func take(
        discoveryKey: DiscoveryKey?, grant: Signed? = nil, reachedAt address: String? = nil, enrollment: Int64? = nil
    ) {
        var changed = identity.host!.update(discoveryKey: discoveryKey)
        if identity.host!.update(grant: grant, device: identity.keys.signing.publicKey) { changed = true }
        if identity.host!.update(reachedAt: address) { changed = true }
        if identity.host!.update(enrollment: enrollment) { changed = true }
        if changed {
            do { try identity.save(dir: dir) } catch { warn("cannot save \(dir): \(error)") }
        }
    }
    guard case .welcome(let welcome) = try? ServerMessage(json: connected.welcome) else { fail("expected welcome first") }
    take(
        discoveryKey: welcome.host.discoveryKey, grant: welcome.host.grant, reachedAt: connected.address,
        enrollment: welcome.host.enrollment)
    print(printable(String(decoding: connected.welcome, as: UTF8.self)))

    let waiting = Waiting()
    /// The connection was let go with /drop: the channel waits for /resume.
    let dropped = Mutex(false)
    /// Sends `op` and waits for its result (the message loop hands it over).
    let request: AttachmentTransfer.Send = { op in
        let command = Command(op)
        let id = command.id ?? command.commandID
        async let result = waiting.result(for: id)
        try await session.send(command)
        return await result
    }
    Task.detached {
        do {
            for try await line in FileHandle.standardInput.bytes.lines {
                let text = line.trimmingCharacters(in: .whitespaces)
                if text.isEmpty { continue }
                if text == "/quit" { break }
                if text == "/unpaired" {
                    try await session.send(json: Data(#"{"t":"unpaired"}"#.utf8))
                    continue
                }
                if text == "/drop" {
                    dropped.withLock { $0 = true }
                    await session.detach(.network("dropped"))
                    continue
                }
                if text == "/resume" {
                    guard let at = endpoint ?? connected.address.flatMap({ NWEndpoint(hostPort: $0) }) else {
                        warn("/resume needs --addr")
                        continue
                    }
                    switch try await session.resume(at: at) {
                    case .resumed:
                        dropped.withLock { $0 = false }
                        printJSON(["resumed": "local"])
                    case .refused(let why): fail("the daemon refused the resumption: \(why)")
                    }
                    continue
                }
                let words = text.split(separator: " ").map(String.init)
                if words.first == "/discard" {
                    guard words.count == 2 else {
                        warn("usage: /discard <id>")
                        continue
                    }
                    try await session.send(Command(.attachDiscard(id: words[1])))
                    continue
                }
                if words.first == "/attach" {
                    let raw = words.count == 4 && words[1] == "--raw"
                    let dropAfter = words.count == 5 && words[1] == "--drop-after" ? Int(words[2]) : nil
                    let path = dropAfter != nil ? words[3] : raw ? words[2] : words.count == 2 ? words[1] : ""
                    guard !path.isEmpty, let file = FileManager.default.contents(atPath: path) else {
                        warn("usage: /attach <file>   or   /attach --raw <file> <mime>   or   /attach --drop-after <n> <file> <mime>")
                        continue
                    }
                    let chunks = OSAllocatedUnfairLock(initialState: 0)
                    let send: AttachmentTransfer.Send = { op in
                        if case .attachChunk = op, let dropAfter {
                            if chunks.withLock({ $0 += 1; return $0 }) > dropAfter {
                                // Cut while this chunk is on its way: whether it arrives is
                                // up to the connection.
                                try await session.send(Command(op))
                                print("dropped")
                                exit(0)
                            }
                        }
                        let result = try await request(op)
                        if case .attachBegin = op, result.ok, case .object(let d)? = result.data,
                           case .integer(let n)? = d["received"], n > 0 {
                            print("resuming at \(n)")
                        }
                        return result
                    }
                    do {
                        var data = file
                        var mime = words.last ?? ""
                        if words.count == 2 {
                            let prepared = try ImagePreparation.prepare(file)
                            data = prepared.data
                            mime = prepared.mime
                        }
                        let attachment = try await AttachmentTransfer.upload(data, mime: mime, send: send)
                        print("attached \(attachment.id)")
                    } catch let AttachmentTransfer.Failure.refused(code, message) {
                        print("attach failed: \(code): \(message?.english ?? "")")
                    } catch {
                        print("attach failed: \(error)")
                    }
                    continue
                }
                if words.first == "/get" {
                    guard words.count == 3 else {
                        warn("usage: /get <id> <file>")
                        continue
                    }
                    do {
                        let got = try await AttachmentTransfer.download(words[1], send: request)
                        try got.data.write(to: URL(fileURLWithPath: words[2]))
                        print("got \(words[1]) \(got.data.count)")
                    } catch let AttachmentTransfer.Failure.refused(code, message) {
                        print("get failed: \(code): \(message?.english ?? "")")
                    } catch {
                        print("get failed: \(error)")
                    }
                    continue
                }
                if words.first == "/send" {
                    guard words.count >= 3, words[1] == "--attach", let target else {
                        warn("usage: /send --attach <id,...> [<text>] (with --session)")
                        continue
                    }
                    let ids = words[2].split(separator: ",").map(String.init)
                    let prefix = "/send --attach \(words[2])"
                    let rest = text.dropFirst(prefix.count).drop { $0 == " " }
                    try await session.send(Command(.promptSend(session: target, text: String(rest), attachments: ids)))
                    continue
                }
                if let name = words.first, launchCommands.contains(name) {
                    guard let op = launchOp(text) else {
                        warn("missing arguments: \(text)")
                        continue
                    }
                    try await session.send(Command(op))
                    continue
                }
                guard let target else {
                    warn("no session to send to (use --session <id>)")
                    continue
                }
                try await session.send(Command(.promptSend(session: target, text: text)))
            }
            // Everything sent must reach the daemon before the connection closes.
            try await session.flush()
        } catch {
            fail("\(error)")
        }
        await session.close()
        exit(0)
    }

    while true {
        do {
            for try await json in session.messages {
                let message: ServerMessage
                do { message = try ServerMessage(json: json) } catch { fail("bad message from the daemon: \(error)") }
                if case .host(let update) = message {
                    // A device was revoked at the Mac: the tags change.
                    take(discoveryKey: update.discoveryKey)
                }
                print(printable(String(decoding: json, as: UTF8.self)))
                if case .result(let r) = message, let id = r.id { await waiting.resolve(id, r) }
            }
            break
        } catch {
            // Let go with /drop, and the channel is kept: the messages go on once /resume has
            // moved it. A connection lost otherwise ends the client.
            // Unless the channel ended: kept since /drop, or already moved by /resume.
            // Dropped first: a /resume that ends meanwhile clears it once the channel moved.
            let wasDropped = dropped.withLock { $0 }
            let ended = await session.closeReason != nil
            let kept = await session.kept
            guard !ended, wasDropped || !kept else { fail("connection closed: \(error)") }
            while dropped.withLock({ $0 }), await session.kept { try? await Task.sleep(for: .milliseconds(20)) }
        }
    }
    exit(0)
}

/// Commands whose results someone waits for, by request id.
actor Waiting {
    private var waiters: [String: CheckedContinuation<CommandResult, Never>] = [:]
    private var early: [String: CommandResult] = [:]

    func result(for id: String) async -> CommandResult {
        if let r = early.removeValue(forKey: id) { return r }
        return await withCheckedContinuation { waiters[id] = $0 }
    }

    func resolve(_ id: String, _ result: CommandResult) {
        if let waiter = waiters.removeValue(forKey: id) {
            waiter.resume(returning: result)
        } else {
            early[id] = result
            if early.count > 100 { early.removeAll() }
        }
    }
}

/// The launch commands `connect` reads; any other line is a prompt.
let launchCommands: Set<String> = ["/candidates", "/launch", "/end", "/vocab"]

/// A launch command typed at `connect` (see the usage), or nil. Options come first, so a
/// prompt can say anything.
func launchOp(_ text: String) -> Command.Op? {
    var rest = Substring(text)
    /// The next word, taken off the front; nil at the end.
    func word() -> String? {
        rest = rest.drop { $0 == " " }
        guard !rest.isEmpty else { return nil }
        let w = rest.prefix { $0 != " " }
        rest = rest.dropFirst(w.count)
        return String(w)
    }
    /// What is left after one separating space, as it was typed; nil if nothing.
    func remainder() -> String? {
        let r = rest.first == " " ? rest.dropFirst() : rest
        return r.isEmpty ? nil : String(r)
    }
    switch word() {
    case "/candidates":
        var first = word()
        var cursor: String?
        if first == "--cursor" {
            guard let c = word() else { return nil }
            cursor = c
            first = word()
        }
        guard let agent = first else { return nil }
        return .launchCandidates(agent: Agent(rawValue: agent), query: remainder(), cursor: cursor)
    case "/launch":
        var first = word()
        let worktree = first == "--worktree"
        if worktree { first = word() }
        var attachments: [String] = []
        if first == "--attach" {
            guard let ids = word() else { return nil }
            attachments = ids.split(separator: ",").map(String.init)
            first = word()
        }
        guard let agent = first, let path = word() else { return nil }
        return .launchStart(
            agent: Agent(rawValue: agent), path: path, worktree: worktree, prompt: remainder(), attachments: attachments)
    case "/vocab":
        guard let kind = word(), let value = word(), word() == nil else { return nil }
        switch kind {
        case "session": return .vocabGet(.session(value))
        case "path": return .vocabGet(.path(value))
        default: return nil
        }
    case "/end":
        guard let kind = word(), let id = word(), word() == nil else { return nil }
        switch kind {
        case "launch": return .sessionEnd(.launch(id))
        case "session": return .sessionEnd(.session(id))
        default: return nil
        }
    default:
        return nil
    }
}

/// One JSON line on stdout.
func printJSON(_ object: [String: Any]) {
    let data = (try? JSONSerialization.data(withJSONObject: object, options: [.sortedKeys, .withoutEscapingSlashes])) ?? Data()
    print(String(decoding: data, as: UTF8.self))
}

/// Forgets the paired host, keeping a pending unpairing of it.
func forget(dir: String) {
    var identity = Identity.load(dir: dir)
    let host = identity.paired
    identity.forgotten = host
    identity.host = nil
    do { try identity.save(dir: dir) } catch { fail("cannot save \(dir): \(error)") }
    printJSON(["forgotten": host.id.text])
}

/// Tells the Mac of the pending unpairing: on the local network, or through the relay at
/// `gateway`.
func unpair(dir: String, at endpoint: NWEndpoint?, gateway: String?) async {
    guard let identity = Identity.stored(dir: dir), let host = identity.forgotten else {
        fail("no pending unpairing in \(dir); forget the host first with denrei-swift-dev forget --dir \(dir)")
    }
    let outcome: UnpairChannel.Outcome
    do {
        if let gateway {
            let relay: RelayClient
            do { relay = try RelayClient(base: gateway) } catch { fail("--gateway: \(error)") }
            outcome = try await UnpairRelay.send(to: host, keys: identity.keys.deviceKeys) { message, grant, signer throws(RelayError) in
                try await relay.send(message, grant: grant, signer: signer)
            }
        } else {
            outcome = try await UnpairChannel.send(to: host, keys: identity.keys.deviceKeys, app: .init(version: "dev"), at: endpoint)
        }
    } catch {
        fail("\(error)")
    }
    // As stored now (a pair may have run meanwhile): only this pending unpairing goes.
    if var now = Identity.stored(dir: dir), now.forgotten?.id == host.id, now.forgotten?.enrollment == host.enrollment {
        now.forgotten = nil
        do { try now.save(dir: dir) } catch { fail("cannot save \(dir): \(error)") }
    }
    switch outcome {
    case .acknowledged: printJSON(["t": "unpaired.ack"])
    case .gone: printJSON(["gone": true])
    }
}

let (positional, options) = parse(CommandLine.arguments.dropFirst())
guard let dir = options["dir"] else { fail(usage) }
let endpoint = options["addr"].map { addr -> NWEndpoint in
    guard let endpoint = NWEndpoint(hostPort: addr) else { fail("--addr takes host:port, such as 127.0.0.1:7400") }
    return endpoint
}
switch positional.first {
case "pair" where positional.count == 2 && options["internet"] != nil:
    guard let gateway = options["gateway"] else { fail("--internet needs --gateway\n\(usage)") }
    await pairInternet(
        link: positional[1], dir: dir, name: options["name"] ?? "denrei-swift-dev", gateway: gateway,
        config: options["rtc-config"], decline: options["decline"] != nil)
case "pair" where positional.count == 2:
    await pair(
        link: positional[1], dir: dir, at: endpoint, name: options["name"] ?? "denrei-swift-dev",
        decline: options["decline"] != nil)
case "connect" where positional.count == 1 && options["internet"] != nil:
    guard let gateway = options["gateway"] else { fail("--internet needs --gateway\n\(usage)") }
    if options["switch"] != nil, endpoint == nil { fail("--switch needs --addr\n\(usage)") }
    await connectInternet(
        dir: dir, gateway: gateway, config: options["rtc-config"], switchTo: options["switch"] != nil ? endpoint : nil)
case "connect" where positional.count == 1:
    await connect(dir: dir, at: endpoint, session: options["session"])
case "forget" where positional.count == 1:
    forget(dir: dir)
case "unpair" where positional.count == 1 && options["internet"] != nil:
    guard let gateway = options["gateway"] else { fail("--internet needs --gateway\n\(usage)") }
    await unpair(dir: dir, at: nil, gateway: gateway)
case "unpair" where positional.count == 1:
    await unpair(dir: dir, at: endpoint, gateway: nil)
default:
    fail(usage)
}
