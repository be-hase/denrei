// denrei-swift-dev: the app's Swift code in a terminal, for checking it against the daemon: the device
// core over its C interface (DeviceCore), the commands as the app writes them (Command), and
// images as it prepares and transfers them (ImagePreparation, AttachmentTransfer).
//
//   denrei-swift-dev pair <link> --dir <dir> --addr <ip:port> [--name <name>]
//       Pairs the device (with the keys kept in <dir>, or new ones) with the daemon at --addr.
//       Prints the fingerprint words as "Words: ..." and the Mac's name as "Mac: ...", confirms
//       them at once, prints the outcome, and keeps the identity in <dir>/device.json (mode 0600).
//   denrei-swift-dev connect --dir <dir> --addr <ip:port> [--session <id>]
//       Connects as the paired device. Every message from the daemon is printed as one JSON
//       line. Each line read from stdin is sent as prompt.send to the session given with
//       --session, except for these, which launch sessions:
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
//       (a path, query, file or id has no spaces)
//       "/quit" or the end of stdin exits, once everything sent has gone. Exits non-zero when
//       the connection fails or ends otherwise.
//
// The connection itself, over both paths, is checked by scripts/device-e2e.py.

import DenreiKit
import Foundation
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
    usage: denrei-swift-dev pair <link> --dir <dir> --addr <ip:port> [--name <name>]
           denrei-swift-dev connect --dir <dir> --addr <ip:port> [--session <id>]
    """

/// Positional arguments and `--name value` options.
func parse(_ args: ArraySlice<String>) -> (positional: [String], options: [String: String]) {
    var positional: [String] = []
    var options: [String: String] = [:]
    var rest = args
    while let arg = rest.popFirst() {
        if arg.hasPrefix("--") {
            guard let value = rest.popFirst() else { fail("\(arg) needs a value\n\(usage)") }
            options[String(arg.dropFirst(2))] = value
        } else {
            positional.append(arg)
        }
    }
    return (positional, options)
}

func pair(link: String, dir: String, at address: String, name: String) {
    var identity = Identity.stored(dir: dir) ?? Identity(name: name, keys: SoftwareDeviceKeys())
    identity.name = name
    let terminal = Terminal(identity, dir: dir)
    guard let ticket = URLComponents(string: link)?.queryItems?.first(where: { $0.name == "t" })?.value,
          let ticket = try? Base64URL.decode(ticket) else { fail("not a pairing link") }
    terminal.find(tag(key: ticket, "denrei-local-pair/1"), at: address)
    terminal.call("pair", ["link": link, "name": name, "model": "denrei-swift-dev"])
    while true {
        let heard = terminal.next()
        switch heard.kind {
        case "pair.words":
            let words = (heard.said["words"] as? [String] ?? []).joined(separator: " ")
            print("Words: \(printable(words))")
            print("Mac: \(printable(heard.said["name"] as? String ?? ""))")
            terminal.call("answer_pairing", ["pairing": heard.said["pairing"] ?? 0, "matches": true])
            print("Waiting for confirmation at the Mac…")
        case "pair.done":
            guard let record = heard.said["host"], terminal.keep(record), let host = terminal.host else {
                fail("cannot store the Mac")
            }
            print(printable("Paired with \(host.name) as \(name)."))
            exit(0)
        case "pair.failed", "pair.given_up": fail(heard.json)
        default: break
        }
    }
}

func connect(dir: String, at address: String, session target: String?) {
    guard let identity = Identity.stored(dir: dir), let host = identity.host else {
        fail("no paired device in \(dir); pair first with denrei-swift-dev pair <link> --dir \(dir)")
    }
    let terminal = Terminal(identity, dir: dir)
    if let key = host.discoveryKey {
        let today = Int(Date.now.timeIntervalSince1970 / 86_400)
        terminal.find(tag(key: key, "denrei-local/1\(today)"), at: address)
    }
    terminal.call("foreground", ["on": true])
    terminal.call("connect", ["host": host.id.text])
    var reading = false
    while true {
        let heard = terminal.next()
        switch heard.kind {
        case "welcome", "msg":
            print(printable(heard.json))
            if case .result(let result)? = try? ServerMessage(json: Data(heard.json.utf8)), let id = result.id {
                terminal.answered(id, result)
            }
            // Read only from here: what is sent before the welcome goes nowhere.
            if !reading {
                reading = true
                Task.detached { await read(terminal, session: target) }
            }
        case "sent": if let id = heard.said["id"] as? String { terminal.went(id) }
        case "not_sent": fail("not sent: \(heard.json)")
        case "removed": fail("the Mac removed this device")
        case "state":
            switch heard.said["state"] as? String {
            case "failed": fail("connection closed: \(heard.json)")
            case "offline": exit(0)
            default: break
            }
        default: break
        }
    }
}

/// Reads the lines of stdin, and disconnects at their end.
func read(_ terminal: Terminal, session target: String?) async {
    while let line = readLine() {
        let text = line.trimmingCharacters(in: .whitespaces)
        if text.isEmpty { continue }
        if text == "/quit" { break }
        await run(text, terminal, session: target)
    }
    // Everything sent must reach the daemon before the connection closes.
    await terminal.allGone()
    terminal.disconnect()
}

/// Runs one line typed at `connect`.
func run(_ text: String, _ terminal: Terminal, session target: String?) async {
    let words = text.split(separator: " ").map(String.init)
    switch words.first {
    case "/discard":
        guard words.count == 2 else { return warn("usage: /discard <id>") }
        terminal.send(Command(.attachDiscard(id: words[1])))
    case "/attach": await attach(words, terminal)
    case "/get":
        guard words.count == 3 else { return warn("usage: /get <id> <file>") }
        do {
            let got = try await AttachmentTransfer.download(words[1], send: terminal.request)
            try got.data.write(to: URL(fileURLWithPath: words[2]))
            print("got \(words[1]) \(got.data.count)")
        } catch {
            print("get failed: \(said(error))")
        }
    case "/send":
        guard words.count >= 3, words[1] == "--attach", let target else {
            return warn("usage: /send --attach <id,...> [<text>] (with --session)")
        }
        let ids = words[2].split(separator: ",").map(String.init)
        let rest = text.dropFirst("/send --attach \(words[2])".count).drop { $0 == " " }
        terminal.send(Command(.promptSend(session: target, text: String(rest), attachments: ids)))
    case let name? where launchCommands.contains(name):
        guard let op = launchOp(text) else { return warn("missing arguments: \(text)") }
        terminal.send(Command(op))
    default:
        guard let target else { return warn("no session to send to (use --session <id>)") }
        terminal.send(Command(.promptSend(session: target, text: text)))
    }
}

func attach(_ words: [String], _ terminal: Terminal) async {
    let raw = words.count == 4 && words[1] == "--raw"
    let dropAfter = words.count == 5 && words[1] == "--drop-after" ? Int(words[2]) : nil
    let path = dropAfter != nil ? words[3] : raw ? words[2] : words.count == 2 ? words[1] : ""
    guard !path.isEmpty, let file = FileManager.default.contents(atPath: path) else {
        return warn("usage: /attach <file>   or   /attach --raw <file> <mime>   or   /attach --drop-after <n> <file> <mime>")
    }
    let chunks = Mutex(0)
    let send: AttachmentTransfer.Send = { op in
        if case .attachChunk = op, let dropAfter, chunks.withLock({ $0 += 1; return $0 }) > dropAfter {
            // Cut while this chunk is on its way: whether it arrives is up to the connection.
            terminal.send(Command(op))
            print("dropped")
            exit(0)
        }
        let result = try await terminal.request(op)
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
    } catch {
        print("attach failed: \(said(error))")
    }
}

/// Why a transfer failed: the Mac's code and message, if it said so.
func said(_ error: any Error) -> String {
    if case AttachmentTransfer.Failure.refused(let code, let message) = error { "\(code): \(message?.english ?? "")" } else { "\(error)" }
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

let (positional, options) = parse(CommandLine.arguments.dropFirst())
guard let dir = options["dir"], let address = options["addr"] else { fail(usage) }
switch positional.first {
case "pair" where positional.count == 2:
    pair(link: positional[1], dir: dir, at: address, name: options["name"] ?? "denrei-swift-dev")
case "connect" where positional.count == 1:
    connect(dir: dir, at: address, session: options["session"])
default:
    fail(usage)
}
