// rca-swift-dev: a terminal device client built on RCAKit, for checking the Swift client
// against the daemon and the relay.
//
//   rca-swift-dev pair <link> --dir <dir> [--name <name>]
//       Pairs a new device. Prints the fingerprint words as "Words: ...", then the outcome,
//       and keeps the identity in <dir>/device.json (mode 0600).
//   rca-swift-dev connect --dir <dir> [--session <id>]
//       Connects as the paired device and sends hello. Every message from the daemon is
//       printed as one JSON line. Each line read from stdin is sent as prompt.send to the
//       session given with --session; "/quit" or the end of stdin exits. Exits non-zero
//       when the connection ends otherwise (the relay closes it, the device is revoked).

import Foundation
import RCAKit

setvbuf(stdout, nil, _IOLBF, 0)

func fail(_ message: String) -> Never {
    FileHandle.standardError.write(Data("rca-swift-dev: \(message)\n".utf8))
    exit(1)
}

let usage = """
    usage: rca-swift-dev pair <link> --dir <dir> [--name <name>]
           rca-swift-dev connect --dir <dir> [--session <id>]
    """

/// The paired device, as kept in <dir>/device.json.
struct Identity: Codable {
    static let file = "device.json"

    var name: String
    var keys: SoftwareDeviceKeys
    var host: PairedHost

    static func load(dir: String) -> Identity {
        let path = (dir as NSString).appendingPathComponent(file)
        guard let data = FileManager.default.contents(atPath: path) else {
            fail("no paired device in \(dir); pair first with rca-swift-dev pair <link> --dir \(dir)")
        }
        do {
            return try JSONDecoder().decode(Identity.self, from: data)
        } catch {
            fail("cannot read \(path): \(error)")
        }
    }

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
        if arg.hasPrefix("--") {
            guard let value = rest.popFirst() else { fail("\(arg) needs a value\n\(usage)") }
            options[String(arg.dropFirst(2))] = value
        } else {
            positional.append(arg)
        }
    }
    return (positional, options)
}

func pair(link text: String, dir: String, name: String) async {
    let link: PairingLink
    do { link = try PairingLink(text) } catch { fail("\(error)") }
    let keys = SoftwareDeviceKeys()
    do {
        let pairing = try await Pairing.start(link, keys: keys.deviceKeys, name: name, model: "rca-swift-dev")
        print("Words: \(pairing.words.joined(separator: " "))")
        print("Waiting for confirmation at the Mac…")
        let host = try await pairing.outcome()
        try Identity(name: name, keys: keys, host: host).save(dir: dir)
        print("Paired with \(host.name) as \(name).")
    } catch {
        fail("\(error)")
    }
}

func connect(dir: String, session target: String?) async {
    let identity = Identity.load(dir: dir)
    let session: ChannelSession
    do {
        session = try await ChannelSession.connect(to: identity.host, keys: identity.keys.deviceKeys)
        try await session.send(Hello(app: .init(version: "dev")))
    } catch {
        fail("\(error)")
    }

    Task.detached {
        do {
            for try await line in FileHandle.standardInput.bytes.lines {
                let text = line.trimmingCharacters(in: .whitespaces)
                if text.isEmpty { continue }
                if text == "/quit" { break }
                guard let target else {
                    FileHandle.standardError.write(Data("no session to send to (use --session <id>)\n".utf8))
                    continue
                }
                try await session.send(Command(.promptSend(session: target, text: text)))
            }
        } catch {
            fail("\(error)")
        }
        await session.close()
        exit(0)
    }

    var welcomed = false
    do {
        for try await json in session.messages {
            let message: ServerMessage
            do { message = try ServerMessage(json: json) } catch { fail("bad message from the daemon: \(error)") }
            switch message {
            case .welcome where !welcomed: welcomed = true
            case _ where !welcomed: fail("expected welcome first")
            default: break
            }
            print(String(decoding: json, as: UTF8.self))
        }
    } catch {
        fail("connection closed: \(error)")
    }
    exit(0)
}

let (positional, options) = parse(CommandLine.arguments.dropFirst())
guard let dir = options["dir"] else { fail(usage) }
switch positional.first {
case "pair" where positional.count == 2:
    await pair(link: positional[1], dir: dir, name: options["name"] ?? "rca-swift-dev")
case "connect" where positional.count == 1:
    await connect(dir: dir, session: options["session"])
default:
    fail(usage)
}
