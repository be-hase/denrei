import CoreImage
import CoreImage.CIFilterBuiltins
import SwiftUI

/// A QR code of `text`, drawn with sharp modules on a white quiet zone.
struct QRCodeView: View {
    let text: String

    var body: some View {
        if let image = Self.image(for: text) {
            Image(decorative: image, scale: 1)
                .interpolation(.none)
                .resizable()
                .aspectRatio(1, contentMode: .fit)
                .padding(12)
                .background(.white, in: .rect(cornerRadius: 8))
                .accessibilityLabel("Pairing QR code")
        } else {
            Text("The QR code couldn't be made. Use Copy Link below.")
                .foregroundStyle(.secondary)
        }
    }

    static func image(for text: String) -> CGImage? {
        let filter = CIFilter.qrCodeGenerator()
        filter.message = Data(text.utf8)
        filter.correctionLevel = "M"
        guard let output = filter.outputImage else { return nil }
        let scaled = output.transformed(by: CGAffineTransform(scaleX: 8, y: 8))
        return CIContext().createCGImage(scaled, from: scaled.extent)
    }
}
