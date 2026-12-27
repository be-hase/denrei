import DenreiRtc
import Foundation

/// What the app makes of one Mac's messages and of what the user does: the sessions, their
/// timelines, the launches, in the Rust core the apps share (`daemon/crates/denrei-app`,
/// docs/adr/0033-one-app-core-in-rust.md), over its C interface. It takes JSON and gives JSON, as
/// `Call` there says.
///
/// Its calls go one after the other, whichever thread they come from, so it can be used from any.
public final class AppCore: Sendable {
    /// Why the core gave no answer.
    public enum Failure: Error, Equatable {
        /// It isn't a call or a question the core can read. Nothing changed.
        case unreadable
        case panicked
        case closed
    }

    private let host = denrei_app_open()

    public init() {}

    deinit { denrei_app_close(host) }

    /// Something the Mac said or the user did: what changed with it.
    public func tell(_ call: Data) throws(Failure) -> Data {
        try Self.answer(to: call) { denrei_app_tell(host, $0, $1, $2) }
    }

    /// A question about no Mac (`Question` in the core).
    public static func ask(_ question: Data) throws(Failure) -> Data {
        try answer(to: question) { denrei_app_ask($0, $1, $2) }
    }

    private static func answer(
        to asked: Data, by call: (UnsafePointer<UInt8>?, Int, UnsafeMutablePointer<denrei_app_answer>) -> Int32
    ) throws(Failure) -> Data {
        var answer = denrei_app_answer()
        let code = asked.withUnsafeBytes { call($0.bindMemory(to: UInt8.self).baseAddress, $0.count, &answer) }
        switch code {
        case DENREI_APP_OK: break
        case DENREI_APP_CLOSED: throw .closed
        case DENREI_APP_PANICKED: throw .panicked
        default: throw .unreadable
        }
        guard let bytes = answer.bytes else { return Data() }
        // Not copied: it goes back to the core once the last to have it lets go.
        return Data(bytesNoCopy: bytes, count: answer.len, deallocator: .custom { bytes, count in
            denrei_app_free(denrei_app_answer(bytes: bytes.assumingMemoryBound(to: UInt8.self), len: count))
        })
    }
}
