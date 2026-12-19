import Foundation

// Text for the user, in the app's language (Localizable.xcstrings). An error's `description`
// stays English, for the log; what a window or the menu shows is its `localizedDescription`.

extension ControlError: LocalizedError, CustomStringConvertible {
    public var description: String {
        switch self {
        case .notRunning: "the denrei daemon is not running"
        case .otherUser: "the control socket is served by another user"
        case .unsupported(let what): "this denrei daemon doesn't support \(what) yet"
        case .closed: "the denrei daemon closed the connection"
        case .daemonChanged: "a different denrei daemon answered"
        case .expired: "the push registration reached the denrei daemon too late"
        case .timedOut: "the denrei daemon didn't answer in time"
        case .badReply(let why): "the denrei daemon sent a reply the app can't read: \(why)"
        case .failed(let message): message
        case .pathTooLong(let path): "the control socket path is too long: \(path)"
        case .system(let code): String(cString: strerror(code))
        case .io(let why): why
        }
    }

    public var errorDescription: String? {
        switch self {
        case .notRunning: String(localized: "The denrei daemon is not running.", bundle: .module)
        case .otherUser: String(localized: "The control socket is served by another user.", bundle: .module)
        case .unsupported(let what):
            String(localized: "This denrei daemon doesn't support \(what) yet.", bundle: .module)
        case .closed: String(localized: "The denrei daemon closed the connection.", bundle: .module)
        case .daemonChanged: String(localized: "A different denrei daemon answered.", bundle: .module)
        case .expired: String(localized: "The push registration reached the denrei daemon too late.", bundle: .module)
        case .timedOut: String(localized: "The denrei daemon didn't answer in time.", bundle: .module)
        case .badReply(let why):
            String(localized: "The denrei daemon sent a reply the app can't read: \(why)", bundle: .module)
        case .failed(let message): DaemonText.shown(message)
        case .pathTooLong(let path):
            String(localized: "The control socket path is too long: \(path)", bundle: .module)
        case .system(let code): SystemText.of(code)
        case .io(let why): why
        }
    }
}

extension ToolLink.Failure: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .occupied(let kind):
            String(localized: "There is already \(ToolLink.noun(kind)) named denrei there, and it isn't a link.", bundle: .module)
        case .system(let code): SystemText.of(code)
        case .moved(let name, let path):
            String(localized: "Cannot put back what was named \(name); it is now at \(path)", bundle: .module)
        case .io(let why): why
        }
    }
}

extension ToolLink {
    /// What `Failure.occupied` found, to put in a sentence.
    public static func noun(_ kind: String) -> String {
        switch kind {
        case "file": String(localized: "a file", bundle: .module)
        case "folder": String(localized: "a folder", bundle: .module)
        default: String(localized: "an item", bundle: .module)
        }
    }
}

/// Where this package's text is.
enum TextBundle {
    static var resources: Bundle { .module }
}

enum SystemText {
    /// The system's words for an `errno`, in the app's language.
    static func of(_ code: Int32) -> String {
        NSError(domain: NSPOSIXErrorDomain, code: Int(code)).localizedDescription
    }
}

/// What the daemon says: how a pairing ended, by its code (docs/spec/05-protocol.md#text-codes),
/// and its errors, in English. What this version knows is given in the app's language;
/// anything else as it came.
public enum DaemonText {
    /// A text with what it says by code: in the app's language when the code is known.
    public static func shown(_ message: String, detail: JSONValue?) -> String {
        let name = detail?["name"]?.stringValue
        switch detail?["code"]?.stringValue {
        case "paired":
            guard let name else { break }
            return String(localized: "Paired with \(name)", bundle: .module)
        case "ticket_expired": return String(localized: "The pairing code expired.", bundle: .module)
        case "new_pairing", "pair_replaced": return String(localized: "Another pairing started.", bundle: .module)
        case "device_gone", "device_left": return String(localized: "The device's connection ended.", bundle: .module)
        case "not_confirmed_at_mac": return String(localized: "Not confirmed at this Mac.", bundle: .module)
        case "cancelled_on_device": return String(localized: "Cancelled on the device.", bundle: .module)
        case "pairing_timed_out": return String(localized: "The pairing timed out.", bundle: .module)
        case "revoked_meanwhile": return String(localized: "The device was revoked meanwhile.", bundle: .module)
        case "bad_confirmation":
            return String(localized: "The device sent something other than its confirmation.", bundle: .module)
        case "bad_device_name":
            return String(localized: "A device's name has 1 to 64 characters, and no control characters.", bundle: .module)
        case "daemon_stopping": return String(localized: "The denrei daemon is stopping.", bundle: .module)
        case "name_taken":
            guard let name else { break }
            // Quoted, as the daemon's English has it.
            let quoted = "\"\(name)\""
            return String(localized: "A device named \(quoted) is already paired.", bundle: .module)
        case "no_host_keys":
            return String(localized: "This Mac has no host keys. Run denrei init, then restart the daemon.", bundle: .module)
        // A pairing the daemon refused for the device's revisions, or one the device
        // cancelled for the Mac's.
        case "app_too_old":
            return String(localized: "denrei on the device is too old for this Mac. Update it on the device.", bundle: .module)
        case "mac_too_old":
            return String(localized: "denrei for Mac on this Mac is too old for the device. Update denrei for Mac.", bundle: .module)
        case "local_path_down":
            return String(
                localized: "The daemon's local network service isn't running. Check [transport] in its config, and its log.", bundle: .module)
        default: break
        }
        return shown(message)
    }

    /// The daemon's English where no code says it (an error a command or the daemon's start
    /// gave): what this version knows word for word, else as it came.
    public static func shown(_ message: String) -> String {
        switch message {
        // The devices (`devices.rename`, `devices.revoke`).
        case "a device name has 1 to 64 characters and no control characters":
            return String(localized: "A device's name has 1 to 64 characters, and no control characters.", bundle: .module)
        case "the denrei daemon is stopping", "the daemon is stopping":
            return String(localized: "The denrei daemon is stopping.", bundle: .module)
        case "cannot revoke the device: the database failed":
            return String(localized: "The device couldn't be revoked: the daemon's database failed.", bundle: .module)
        // Push.
        case "this Mac has no host keys; run denrei init":
            return String(localized: "no host keys; run denrei init", bundle: .module)
        case "no gateway URL": return String(localized: "no push gateway is set", bundle: .module)
        case "the Mac app's gateway must be https to a public host name; set push.gateway in the config for another one":
            return String(
                localized: "the app's push gateway must be https to a public host name; for another one, set push.gateway in the config",
                bundle: .module)
        case "no bind challenge arrived; check the Mac app's push setup":
            return String(localized: "no push arrived to confirm this Mac; check the app's push setup", bundle: .module)
        case "the gateway's answer is malformed":
            return String(localized: "the push gateway's answer can't be read", bundle: .module)
        case "the push service is not running": return String(localized: "the push service is not running", bundle: .module)
        case DaemonStatus.unknownReason: return String(localized: "unknown reason", bundle: .module)
        default: break
        }
        // The daemon's start, over a database a newer version wrote.
        if message.hasPrefix("the database is from a newer denrei for Mac (") {
            return String(localized: "The daemon's database is from a newer denrei for Mac. Update denrei for Mac.", bundle: .module)
        }
        if let name = message.dropping(suffix: " is being paired right now; try again in a moment") {
            return String(localized: "\(name) is being paired right now. Try again in a moment.", bundle: .module)
        }
        if let lock = message.dropping(prefix: "another denrei daemon is already running (lock ")?.dropping(suffix: ")") {
            return String(localized: "another denrei daemon is already running (lock \(lock))", bundle: .module)
        }
        if let socket = message.dropping(prefix: "another denrei daemon is already running (")?.dropping(suffix: ")") {
            return String(localized: "another denrei daemon is already running (\(socket))", bundle: .module)
        }
        if let path = message.dropping(suffix: " exists and is not a socket; refusing to replace it") {
            return String(localized: "\(path) isn't a socket, so the daemon doesn't replace it", bundle: .module)
        }
        // The path, then why.
        if let what = message.dropping(prefix: "cannot bind ") {
            return String(localized: "cannot open the control socket \(what)", bundle: .module)
        }
        if let why = message.dropping(prefix: "cannot reach the gateway: ") {
            return String(localized: "cannot reach the push gateway: \(why)", bundle: .module)
        }
        if let answer = message.dropping(prefix: "the gateway answered ") {
            return String(localized: "the push gateway answered \(answer)", bundle: .module)
        }
        if let name = message.dropping(prefix: "a device named ")?.dropping(suffix: " is already paired") {
            return String(localized: "A device named \(name) is already paired.", bundle: .module)
        }
        if let name = message.dropping(prefix: "no paired device ") {
            return String(localized: "No paired device \(name)", bundle: .module)
        }
        return message
    }
}

private extension String {
    /// What follows `prefix`, or `nil` without it (or with nothing after it).
    func dropping(prefix: String) -> String? {
        hasPrefix(prefix) && count > prefix.count ? String(dropFirst(prefix.count)) : nil
    }

    func dropping(suffix: String) -> String? {
        hasSuffix(suffix) && count > suffix.count ? String(dropLast(suffix.count)) : nil
    }
}
