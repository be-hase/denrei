import Darwin
import Foundation

/// Installs the command-line tool as a symbolic link. Only a symbolic link already at the
/// path is replaced; anything else stays untouched and the install is refused.
public enum ToolLink {
    public enum Failure: Error, Equatable, Sendable {
        /// Something that isn't a symbolic link has the name.
        case occupied(kind: String)
        case io(String)
    }

    public static func install(target: URL, at link: URL) throws(Failure) {
        let directory = link.deletingLastPathComponent()
        do {
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        } catch {
            throw .io(error.localizedDescription)
        }
        let path = link.path
        guard let kind = try kind(at: path) else {
            try create(target.path, at: path)
            return
        }
        guard kind == "link" else { throw .occupied(kind: kind) }
        if (try? FileManager.default.destinationOfSymbolicLink(atPath: path)) == target.path { return }
        // The new link is made beside the old one and swapped with it in one step, so
        // whatever is at the path then (even if it changed since it was looked at) is never
        // removed unless it is a link: anything else is swapped back.
        let spare = link.deletingLastPathComponent()
            .appending(path: ".\(link.lastPathComponent).\(UUID().uuidString)").path
        try create(target.path, at: spare)
        if renamex_np(spare, path, UInt32(RENAME_SWAP)) != 0 {
            let e = errno
            unlink(spare)
            // Gone meanwhile: nothing to replace.
            if e == ENOENT {
                try create(target.path, at: path)
                return
            }
            throw .io(String(cString: strerror(e)))
        }
        let swapped = (try? Self.kind(at: spare)) ?? nil
        if swapped == "link" {
            unlink(spare)
            return
        }
        // Not a link after all: put it back, and remove the new link.
        // Accepted: if something else again took the name between the two swaps, it ends up
        // at the spare name, and the error says where. Only a process of this user racing
        // the install in that instant can cause it, and nothing is removed either way.
        guard renamex_np(spare, path, UInt32(RENAME_SWAP)) == 0 else {
            throw .io("Cannot put back what was named \(link.lastPathComponent); it is now at \(spare)")
        }
        if (try? Self.kind(at: spare)) == "link" { unlink(spare) }
        throw .occupied(kind: swapped ?? "item")
    }

    private static func create(_ target: String, at path: String) throws(Failure) {
        if symlink(target, path) != 0 {
            let e = errno
            if e == EEXIST { throw .occupied(kind: (try? kind(at: path)).flatMap { $0 } ?? "file") }
            throw .io(String(cString: strerror(e)))
        }
    }

    /// What is at `path` without following a link: "link", "folder", "file" or "item";
    /// `nil` if nothing.
    static func kind(at path: String) throws(Failure) -> String? {
        var st = stat()
        if lstat(path, &st) != 0 {
            if errno == ENOENT { return nil }
            throw .io(String(cString: strerror(errno)))
        }
        switch st.st_mode & S_IFMT {
        case S_IFLNK: return "link"
        case S_IFDIR: return "folder"
        case S_IFREG: return "file"
        default: return "item"
        }
    }
}

extension ToolLink.Failure: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .occupied(let kind): "There is already a \(kind) named rca there, and it isn't a link."
        case .io(let why): why
        }
    }
}
