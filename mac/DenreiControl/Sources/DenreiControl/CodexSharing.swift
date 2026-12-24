import Foundation

/// Opening the ChatGPT app on the user's resident Codex app-server
/// (docs/spec/08-setup-and-operations.md#one-codex-for-the-chatgpt-app-too).
public enum CodexSharing {
    /// The environment variable the app reads the address from.
    public static let variable = "CODEX_APP_SERVER_WS_URL"

    /// The address of the app-server whose control socket is at `path`. The host has to be
    /// `localhost`: the app takes any other through a proxy. Nil for a path that can't be written
    /// in one as it is.
    public static func address(socket path: String) -> String? {
        let plain = CharacterSet(charactersIn: "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789/._-+@")
        guard path.hasPrefix("/"), path.unicodeScalars.allSatisfy(plain.contains) else { return nil }
        return "ws+unix://localhost\(path):/rpc"
    }
}
