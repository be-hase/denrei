import AVFoundation
import ImageIO
import UniformTypeIdentifiers

// denrei-video <file>
//
// Says what a video is, for the daemon (docs/spec/02-agent-adapters.md#videos): its size as it is
// shown, its length, and stills of it, on sheets of four, each with its time. Agents look at images,
// not at videos. The answer is JSON on standard output, the sheets as JPEG in base64; the video is
// only read. Exit status 3: the file is no video that stills can be cut out of.
//
// A process of its own: what a video does to the decoder doesn't reach the daemon.

/// The most stills, and how many go on a sheet.
let mostStills = 24, onSheet = 4
/// The time the whole of it may take, in seconds: the system then ends the process.
alarm(20)

guard CommandLine.arguments.count == 2 else {
    FileHandle.standardError.write(Data("usage: denrei-video <file>\n".utf8))
    exit(2)
}

struct Unreadable: Error {}

struct Answer: Encodable {
    var width: Int
    var height: Int
    var seconds: Double
    /// The first still, for a preview.
    var first: Data
    var sheets: [Sheet]
}

struct Sheet: Encodable {
    /// The times of its first and last still, in seconds.
    var from: Double
    var to: Double
    var jpeg: Data
}

func jpeg(_ image: CGImage) throws -> Data {
    let data = NSMutableData()
    guard let out = CGImageDestinationCreateWithData(data, UTType.jpeg.identifier as CFString, 1, nil) else {
        throw Unreadable()
    }
    CGImageDestinationAddImage(out, image, [kCGImageDestinationLossyCompressionQuality: 0.75] as CFDictionary)
    guard CGImageDestinationFinalize(out) else { throw Unreadable() }
    return data as Data
}

/// `m:ss.t`
func written(_ seconds: Double) -> String {
    let tenths = Int((seconds * 10).rounded())
    return String(format: "%d:%02d.%d", tenths / 600, tenths / 10 % 60, tenths % 10)
}

/// Stills side by side (upright ones) or two by two, each with its time under it.
func sheet(_ stills: [(image: CGImage, at: Double)]) throws -> CGImage {
    let width = stills.map(\.image.width).max() ?? 0, height = stills.map(\.image.height).max() ?? 0
    let columns = height > width ? onSheet : onSheet / 2, rows = (stills.count + columns - 1) / columns
    let gap = 8, foot = 40
    guard width > 0, height > 0, let page = CGContext(
        data: nil, width: columns * (width + gap) + gap, height: rows * (height + foot + gap) + gap,
        bitsPerComponent: 8, bytesPerRow: 0, space: CGColorSpace(name: CGColorSpace.sRGB)!,
        bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)
    else { throw Unreadable() }
    page.setFillColor(CGColor(gray: 1, alpha: 1))
    page.fill(CGRect(x: 0, y: 0, width: page.width, height: page.height))
    let font = CTFontCreateWithName("Helvetica-Bold" as CFString, 28, nil)
    for (n, still) in stills.enumerated() {
        let x = gap + n % columns * (width + gap)
        let top = page.height - gap - n / columns * (height + foot + gap)
        page.draw(still.image, in: CGRect(x: x, y: top - still.image.height, width: still.image.width, height: still.image.height))
        let line = CTLineCreateWithAttributedString(NSAttributedString(
            string: written(still.at),
            attributes: [NSAttributedString.Key(kCTFontAttributeName as String): font]))
        page.textPosition = CGPoint(x: x, y: top - height - 30)
        CTLineDraw(line, page)
    }
    guard let image = page.makeImage() else { throw Unreadable() }
    return image
}

func look(at file: URL) async throws -> Answer {
    let asset = AVURLAsset(url: file)
    guard let track = try await asset.loadTracks(withMediaType: .video).first else { throw Unreadable() }
    let (size, turn) = try await track.load(.naturalSize, .preferredTransform)
    let shown = CGRect(origin: .zero, size: size).applying(turn)
    let seconds = try await asset.load(.duration).seconds
    guard seconds.isFinite, seconds > 0, shown.width >= 1, shown.height >= 1, shown.width <= 8192, shown.height <= 8192
    else { throw Unreadable() }

    let generator = AVAssetImageGenerator(asset: asset)
    generator.appliesPreferredTrackTransform = true
    generator.maximumSize = shown.height > shown.width ? CGSize(width: 540, height: 1080) : CGSize(width: 960, height: 960)
    // An HDR video looks as it does on other screens.
    generator.dynamicRangePolicy = .forceSDR
    let near = CMTime(value: 1, timescale: 20)
    generator.requestedTimeToleranceBefore = near
    generator.requestedTimeToleranceAfter = near

    // One a second, further apart in a long one.
    let wanted = min(mostStills, max(onSheet, Int(seconds.rounded(.up))))
    let count = (wanted + onSheet - 1) / onSheet * onSheet
    var first: Data?
    var sheets: [Sheet] = []
    for start in stride(from: 0, to: count, by: onSheet) {
        var stills: [(image: CGImage, at: Double)] = []
        for n in start..<start + onSheet {
            let at = CMTime(seconds: seconds * (Double(n) + 0.5) / Double(count), preferredTimescale: 600)
            let (image, actual) = try await generator.image(at: at)
            if first == nil { first = try jpeg(image) }
            stills.append((image, actual.seconds))
        }
        sheets.append(Sheet(from: stills[0].at, to: stills[onSheet - 1].at, jpeg: try jpeg(sheet(stills))))
    }
    guard let first else { throw Unreadable() }
    return Answer(width: Int(shown.width.rounded()), height: Int(shown.height.rounded()), seconds: seconds, first: first, sheets: sheets)
}

do {
    let answer = try await look(at: URL(fileURLWithPath: CommandLine.arguments[1]))
    FileHandle.standardOutput.write(try JSONEncoder().encode(answer))
} catch {
    FileHandle.standardError.write(Data("not a video that can be read: \(error)\n".utf8))
    exit(3)
}
