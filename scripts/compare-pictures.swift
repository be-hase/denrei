// Compares two directories of pictures by name: `<before> <after> <out>`. For each picture that
// differs, `out` gets one with both and, at the right, where they do; what differs is printed.
// scripts/screens.py runs it.

import AppKit

struct Picture {
    let image: CGImage, width: Int, height: Int, bytes: [UInt8]

    init?(_ url: URL) {
        guard let source = CGImageSourceCreateWithURL(url as CFURL, nil), let image = CGImageSourceCreateImageAtIndex(source, 0, nil) else { return nil }
        let width = image.width, height = image.height
        var bytes = [UInt8](repeating: 0, count: width * height * 4)
        let drawn = bytes.withUnsafeMutableBytes { buffer in
            let context = CGContext(data: buffer.baseAddress, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width * 4,
                                    space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
            context?.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
            return context != nil
        }
        guard drawn else { return nil }
        (self.image, self.width, self.height, self.bytes) = (image, width, height, bytes)
    }
}

/// Whether the pixel of `a` at `x`, `y` looks like one of `b` there or right next to it, `off` by no more.
func found(_ a: Picture, _ x: Int, _ y: Int, in b: Picture, off: Int) -> Bool {
    let i = (y * a.width + x) * 4
    for v in max(0, y - 1)...min(b.height - 1, y + 1) {
        for u in max(0, x - 1)...min(b.width - 1, x + 1) {
            let j = (v * b.width + u) * 4
            if (0..<3).allSatisfy({ abs(Int(a.bytes[i + $0]) - Int(b.bytes[j + $0])) <= off }) { return true }
        }
    }
    return false
}

/// Where `a` and `b` differ, as a picture, and in how many pixels. From one time to the next, edges are
/// drawn a little lighter or darker, and a text half a pixel further: a small difference counts only
/// where there is a lot of it, as when the color of the background changed: more than the shadow of
/// a glass button, which iOS draws lighter or darker too.
func difference(_ a: Picture, _ b: Picture) -> (CGImage, Int) {
    let width = max(a.width, b.width), height = max(a.height, b.height)
    var out = [UInt8](repeating: 255, count: width * height * 4), count = 0, small = 0
    for y in 0..<height {
        for x in 0..<width {
            let o = (y * width + x) * 4
            guard x < a.width, y < a.height, x < b.width, y < b.height else {
                (out[o], out[o + 1], out[o + 2]) = (230, 0, 0)
                count += 1
                continue
            }
            let j = (y * b.width + x) * 4
            if !found(a, x, y, in: b, off: 24) || !found(b, x, y, in: a, off: 24) {
                (out[o], out[o + 1], out[o + 2]) = (230, 0, 0)
                count += 1
            } else if !found(a, x, y, in: b, off: 1) || !found(b, x, y, in: a, off: 1) {
                (out[o], out[o + 1], out[o + 2]) = (240, 150, 0)
                small += 1
            } else {
                let gray = 200 + (Int(b.bytes[j]) + Int(b.bytes[j + 1]) + Int(b.bytes[j + 2])) / 3 * 55 / 255
                for c in 0..<3 { out[o + c] = UInt8(gray) }
            }
        }
    }
    let image = CGImage(
        width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: width * 4,
        space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue),
        provider: CGDataProvider(data: Data(out) as CFData)!, decode: nil, shouldInterpolate: false, intent: .defaultIntent)!
    return (image, count + (small > width * height / 40 ? small : 0))
}

func write(_ images: [CGImage], to url: URL) {
    let gap = 24, width = images.reduce(gap) { $0 + $1.width + gap }, height = images.map(\.height).max()! + 2 * gap
    let context = CGContext(data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: 0,
                            space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    context.setFillColor(gray: 0.6, alpha: 1)
    context.fill(CGRect(x: 0, y: 0, width: width, height: height))
    var x = gap
    for image in images {
        context.draw(image, in: CGRect(x: x, y: height - gap - image.height, width: image.width, height: image.height))
        x += image.width + gap
    }
    try! NSBitmapImageRep(cgImage: context.makeImage()!).representation(using: .png, properties: [:])!.write(to: url)
}

let arguments = CommandLine.arguments
guard arguments.count == 4 else { fatalError("usage: compare-pictures <before> <after> <out>") }
let (before, after, out) = (URL(fileURLWithPath: arguments[1]), URL(fileURLWithPath: arguments[2]), URL(fileURLWithPath: arguments[3]))
nonisolated(unsafe) let files = FileManager.default
func names(_ directory: URL) -> Set<String> {
    Set((try! files.contentsOfDirectory(atPath: directory.path)).filter { $0.hasSuffix(".png") })
}
let old = names(before), new = names(after), all = old.union(new).sorted()
guard !all.isEmpty else { fatalError("no pictures") }
var lines = [String?](repeating: nil, count: all.count)
lines.withUnsafeMutableBufferPointer { lines in
    nonisolated(unsafe) let lines = lines
    DispatchQueue.concurrentPerform(iterations: all.count) { n in
        let name = all[n]
        guard old.contains(name) else { return lines[n] = "\(name): only after" }
        guard new.contains(name) else { return lines[n] = "\(name): only before" }
        let (a, b) = (before.appending(path: name), after.appending(path: name))
        if files.contentsEqual(atPath: a.path, andPath: b.path) { return }
        guard let x = Picture(a), let y = Picture(b) else { return lines[n] = "\(name): can't be read" }
        let (where_, count) = difference(x, y)
        guard count > 0 else { return }
        write([x.image, y.image, where_], to: out.appending(path: name))
        lines[n] = "\(name): \(count) pixels"
    }
}
let differ = lines.compactMap(\.self)
differ.forEach { print($0) }
print("\(all.count) pictures, \(differ.count) differ.")
exit(differ.isEmpty ? 0 : 1)
