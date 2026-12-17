import Foundation
import Synchronization
import DenreiKit

// Alerts and their actions, as the Notification Service Extension and the app handle them
// (docs/spec/08-notifications.md): `notify` and `act`.

/// The alert files kept beside device.json: the verified records, the ids seen, the outbox.
struct AlertFiles {
    let records: AlertRecords
    let seen: SeenAlerts
    let outbox: Outbox

    init(dir: String) {
        let base = URL(fileURLWithPath: dir, isDirectory: true)
        records = AlertRecords(directory: base.appending(path: "alerts", directoryHint: .isDirectory))
        seen = SeenAlerts(url: base.appending(path: "alerts-seen.json"))
        outbox = Outbox(url: base.appending(path: "outbox.json"))
    }
}

func userInfo(_ text: String) -> [AnyHashable: Any] {
    guard let data = text.data(using: .utf8), let object = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
    else { fail("the push must be a JSON object") }
    return object
}

/// Opens and checks an alert as the extension does, keeps its record and id, and prints how
/// it shows and the actions offered with it. Exits non-zero when the generic text stays.
func notify(_ text: String, dir: String) {
    let identity = Identity.load(dir: dir)
    let files = AlertFiles(dir: dir)
    let receiver = AlertReceiver(
        hosts: [identity.paired], deviceID: identity.keys.deviceKeys.id, box: identity.keys.box, records: files.records,
        seen: files.seen, approvalsOpenApp: false)
    switch receiver.receive(userInfo(text)) {
    case .alert(let p, let key):
        var out: [String: Any] = [
            "title": printable(p.title), "body": printable(p.body), "sound": p.sound, "key": key,
            "actions": AlertAction.offered(for: p.record, approvalsOpenApp: false, nowMS: Date.now.unixMilliseconds)
                .map { String($0.rawValue.dropFirst("denrei.".count)) },
        ]
        out["thread"] = p.thread
        out["category"] = p.category
        out["level"] = p.level?.rawValue
        if let approval = p.record?.approval {
            out["approval"] = [
                "n": approval.n, "digest": approval.digest, "complete": approval.complete,
                "diff_partial": approval.diffPartial ?? false, "session_rules": SessionRules.lines(approval.sessionRules),
            ]
        }
        if let turn = p.record?.turn {
            out["turn"] = ["epoch": turn.epoch, "after_seq": turn.afterSeq, "running": turn.running]
        }
        printJSON(out)
    case .signaling:
        printJSON(["signaling": true])
    case .generic(let why):
        printJSON(["generic": true, "why": printable(why)])
        exit(1)
    }
}

/// Takes an action on an alert that `notify` kept, as the app does: the command comes from
/// the verified record, goes into the outbox, and out as an urgent sealed push. Without
/// `gateway`, prints the request body instead.
func act(_ text: String, action name: String, reply: String?, dir: String, gateway url: String?) async {
    let identity = Identity.load(dir: dir)
    let files = AlertFiles(dir: dir)
    guard let action = AlertAction(rawValue: "denrei.\(name)"), action != .open else {
        fail("the action is allow, allow_session, deny, reply or stop")
    }
    guard let key = AlertRecords.key(userInfo: userInfo(text)) else { fail("not a sealed push") }
    let printed = Mutex<Bool>(false)
    let post: @Sendable (PushBody) async throws(GatewayError) -> Void
    if let url {
        let client: GatewayClient
        do { client = try GatewayClient(base: url) } catch { fail("--gateway: \(error)") }
        post = { body throws(GatewayError) in try await client.push(body) }
    } else {
        post = { body in
            print(String(decoding: body.jsonData, as: UTF8.self))
            printed.withLock { $0 = true }
        }
    }
    let sender = ActionSender(outbox: files.outbox, post: post)
    let outcome = await sender.act(
        action, record: files.records.get(key), text: reply, host: identity.paired, keys: identity.keys.deviceKeys)
    switch outcome {
    case .sent(let id):
        if !printed.withLock({ $0 }) { printJSON(["ok": true, "command_id": id]) }
    case .notSent(let id, let why):
        printJSON(["ok": false, "command_id": id, "error": printable(why)])
        exit(1)
    case .tooLarge(let id):
        printJSON(["ok": false, "command_id": id, "error": "too large for a push"])
        exit(1)
    case .notKept(let why):
        printJSON(["ok": false, "error": printable(why)])
        exit(1)
    case .refused(let why):
        printJSON(["ok": false, "error": why.description])
        exit(1)
    }
}
