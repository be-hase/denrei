import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

/// An image or a video ready to upload: JPEG, PNG or MP4, oriented, within the size limits, with no
/// metadata (no location) (docs/spec/07-ios-app.md#images).
public struct PreparedImage: Sendable, Equatable {
    public var data: Data
    /// `image/jpeg`, `image/png` or `video/mp4`.
    public var mime: String
    public var width: Int
    public var height: Int
    /// A video: how long it is.
    public var seconds: Int?

    public init(data: Data, mime: String, width: Int, height: Int, seconds: Int? = nil) {
        self.data = data
        self.mime = mime
        self.width = width
        self.height = height
        self.seconds = seconds
    }
}

public enum ImagePreparation {
    /// What an image is sent as.
    public enum Format: String, Sendable, CaseIterable {
        /// PNG when the image has transparency; otherwise JPEG, unless that is larger than PNG
        /// for an image that came as PNG (or another lossless format).
        case automatic
        case jpeg
        case png
    }

    public enum Failure: Error, Equatable, CustomStringConvertible {
        /// Not an image this device can read.
        case unreadable
        /// Larger than the Mac takes, even after downscaling.
        case tooLarge(bytes: Int)

        public var description: String {
            switch self {
            case .unreadable: "not an image this device can read"
            case .tooLarge(let bytes):
                "too large to send (\(ByteCountFormatter.string(fromByteCount: Int64(bytes), countStyle: .file)), at most 10 MB)"
            }
        }
    }

    public static let defaultLongEdge = 2048
    static let jpegQuality = 0.85

    /// Downscales `source` so its long edge is at most `longEdge` pixels (never up), applies
    /// its orientation, and encodes it as `format` says, leaving out all metadata.
    public static func prepare(_ source: Data, longEdge: Int = defaultLongEdge, format: Format = .automatic) throws(Failure)
        -> PreparedImage
    {
        guard let image = CGImageSourceCreateWithData(source as CFData, nil) else { throw .unreadable }
        return try prepare(image, longEdge: longEdge, format: format)
    }

    /// As `prepare(_:)`, from a file: read as it is decoded, never whole into memory.
    public static func prepare(contentsOf url: URL, longEdge: Int = defaultLongEdge, format: Format = .automatic)
        throws(Failure) -> PreparedImage
    {
        let options = [kCGImageSourceShouldCache: false] as CFDictionary
        guard let image = CGImageSourceCreateWithURL(url as CFURL, options) else { throw .unreadable }
        return try prepare(image, longEdge: longEdge, format: format)
    }

    private static func prepare(_ image: CGImageSource, longEdge: Int, format: Format) throws(Failure) -> PreparedImage {
        guard CGImageSourceGetCount(image) > 0,
              let props = CGImageSourceCopyPropertiesAtIndex(image, 0, nil) as? [CFString: Any],
              let width = props[kCGImagePropertyPixelWidth] as? Int, let height = props[kCGImagePropertyPixelHeight] as? Int,
              width > 0, height > 0
        else { throw .unreadable }
        let edge = max(1, min(longEdge, AttachmentTransfer.maxSide, max(width, height)))
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: edge,
            kCGImageSourceShouldCacheImmediately: true,
        ]
        guard let scaled = CGImageSourceCreateThumbnailAtIndex(image, 0, options as CFDictionary) else { throw .unreadable }
        let type = CGImageSourceGetType(image).flatMap { UTType($0 as String) }
        let lossless = type.map { !$0.conforms(to: .jpeg) && !$0.conforms(to: .heic) && !$0.conforms(to: .heif) } ?? true
        let transparent = hasTransparency(scaled)

        let encoded: (Data, String)
        switch format {
        case .png:
            encoded = (try png(scaled), "image/png")
        case .jpeg:
            encoded = (try jpeg(transparent ? flattened(scaled) : scaled), "image/jpeg")
        case .automatic:
            if transparent {
                encoded = (try png(scaled), "image/png")
            } else {
                let j = try jpeg(scaled)
                // A screenshot or a drawing may be smaller as PNG.
                if lossless, let p = try? png(scaled), p.count < j.count {
                    encoded = (p, "image/png")
                } else {
                    encoded = (j, "image/jpeg")
                }
            }
        }
        guard encoded.0.count <= AttachmentTransfer.maxBytes else { throw .tooLarge(bytes: encoded.0.count) }
        return PreparedImage(data: encoded.0, mime: encoded.1, width: scaled.width, height: scaled.height)
    }

    /// Whether any pixel isn't fully opaque.
    static func hasTransparency(_ image: CGImage) -> Bool {
        switch image.alphaInfo {
        case .none, .noneSkipFirst, .noneSkipLast: return false
        default: break
        }
        // A strip of rows at a time, so that a large image needs little memory to check.
        let w = image.width, h = image.height, rows = 256
        var pixels = [UInt8](repeating: 0, count: w * min(rows, h) * 4)
        var top = 0
        while top < h {
            let n = min(rows, h - top)
            guard let strip = image.cropping(to: CGRect(x: 0, y: top, width: w, height: n)) else { return true }
            let opaque = pixels.withUnsafeMutableBytes { buffer -> Bool in
                guard let context = CGContext(
                    data: buffer.baseAddress, width: w, height: n, bitsPerComponent: 8, bytesPerRow: w * 4,
                    space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
                else { return false }
                context.clear(CGRect(x: 0, y: 0, width: w, height: n))
                context.draw(strip, in: CGRect(x: 0, y: 0, width: w, height: n))
                var i = 3
                while i < w * n * 4 {
                    if buffer[i] != 255 { return false }
                    i += 4
                }
                return true
            }
            if !opaque { return true }
            top += n
        }
        return false
    }

    /// On white: JPEG has no transparency.
    static func flattened(_ image: CGImage) throws(Failure) -> CGImage {
        guard let context = CGContext(
            data: nil, width: image.width, height: image.height, bitsPerComponent: 8, bytesPerRow: 0,
            space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)
        else { throw .unreadable }
        context.setFillColor(CGColor(red: 1, green: 1, blue: 1, alpha: 1))
        context.fill(CGRect(x: 0, y: 0, width: image.width, height: image.height))
        context.draw(image, in: CGRect(x: 0, y: 0, width: image.width, height: image.height))
        guard let flat = context.makeImage() else { throw .unreadable }
        return flat
    }

    static func jpeg(_ image: CGImage) throws(Failure) -> Data {
        try encode(image, as: .jpeg, [kCGImageDestinationLossyCompressionQuality: jpegQuality])
    }

    static func png(_ image: CGImage) throws(Failure) -> Data {
        try encode(image, as: .png, [:])
    }

    /// Only the pixels: no properties of the source (EXIF, GPS) are written.
    private static func encode(_ image: CGImage, as type: UTType, _ options: [CFString: Any]) throws(Failure) -> Data {
        let out = NSMutableData()
        guard let destination = CGImageDestinationCreateWithData(out, type.identifier as CFString, 1, nil) else {
            throw .unreadable
        }
        CGImageDestinationAddImage(destination, image, options as CFDictionary)
        guard CGImageDestinationFinalize(destination) else { throw .unreadable }
        return out as Data
    }
}
