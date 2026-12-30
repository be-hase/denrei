import AVFoundation
import CoreGraphics
import Foundation

/// Makes a video ready to send (docs/spec/07-ios-app.md#videos).
public enum VideoPreparation {
    public enum Failure: Error, Equatable, CustomStringConvertible {
        /// Not a video this device can read.
        case unreadable
        /// Larger than the Mac takes, even compressed.
        case tooLarge
        /// Cut off by the system (the app left the screen): it may be tried again.
        case interrupted

        public var description: String {
            switch self {
            case .unreadable: "not a video this device can read"
            case .tooLarge: "too large to send, even compressed"
            case .interrupted: "the system stopped compressing the video"
            }
        }
    }

    /// Longer than this, it would be far past the limit however it is compressed: said at once.
    static let longest: TimeInterval = 15 * 60

    /// What a second of it takes, about, as in the Android app: the preset alone takes two or three
    /// times that for a recording of a screen, whose text is as easy to read with less.
    static let bitsPerSecond = 3_000_000.0

    /// Compresses the video in `file` to an MP4 of at most 1280x720 (or 720x1280), without its
    /// metadata (no location). `limit`: the most bytes the Mac takes.
    public static func prepare(_ file: URL, limit: Int) async throws -> PreparedImage {
        let source = AVURLAsset(url: file)
        guard let duration = try? await source.load(.duration).seconds, duration.isFinite, duration > 0,
              let tracks = try? await source.loadTracks(withMediaType: .video), !tracks.isEmpty
        else { throw Failure.unreadable }
        try Task.checkCancellation()
        guard duration <= longest else { throw Failure.tooLarge }
        guard let export = AVAssetExportSession(asset: source, presetName: AVAssetExportPreset1280x720) else {
            throw Failure.unreadable
        }
        export.metadataItemFilter = .forSharing()
        export.shouldOptimizeForNetworkUse = true
        // Something to aim at: a video that needs more is larger, not cut short.
        export.fileLengthLimit = Int64(bitsPerSecond / 8 * duration)
        let made = FileManager.default.temporaryDirectory.appending(path: "video-\(UUID().uuidString).mp4")
        defer { try? FileManager.default.removeItem(at: made) }
        do {
            try await export.export(to: made, as: .mp4)
        } catch {
            try Task.checkCancellation()
            #if os(iOS)
            if let code = (error as? AVError)?.code, code == .operationInterrupted || code == .mediaServicesWereReset {
                throw Failure.interrupted
            }
            #endif
            throw Failure.unreadable
        }
        // Mapped, not read: it stays there without its name.
        guard let data = try? Data(contentsOf: made, options: .alwaysMapped), !data.isEmpty else { throw Failure.unreadable }
        guard data.count <= limit else { throw Failure.tooLarge }
        guard let look = await look(made) else { throw Failure.unreadable }
        return PreparedImage(data: data, mime: Attachment.video, width: look.width, height: look.height, seconds: look.seconds)
    }

    /// The size and length of an MP4, whatever its file is called.
    public static func look(_ file: URL) async -> (width: Int, height: Int, seconds: Int)? {
        let asset = asset(file)
        guard let duration = try? await asset.load(.duration).seconds, duration.isFinite, duration > 0,
              let track = try? await asset.loadTracks(withMediaType: .video).first,
              let (size, turn) = try? await track.load(.naturalSize, .preferredTransform)
        else { return nil }
        let shown = CGRect(origin: .zero, size: size).applying(turn)
        return (Int(shown.width.rounded()), Int(shown.height.rounded()), max(1, Int(duration.rounded())))
    }

    /// The first picture of an MP4, no larger than `edge` on a side.
    public static func still(_ file: URL, edge: CGFloat) async -> CGImage? {
        let generator = AVAssetImageGenerator(asset: asset(file))
        generator.appliesPreferredTrackTransform = true
        generator.maximumSize = CGSize(width: edge, height: edge)
        return try? await generator.image(at: .zero).image
    }

    /// An MP4 as macOS and iOS play it when its name doesn't say what it is.
    public static func asset(_ file: URL) -> AVURLAsset {
        AVURLAsset(url: file, options: [AVURLAssetOverrideMIMETypeKey: Attachment.video])
    }
}
