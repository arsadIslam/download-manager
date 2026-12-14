import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

/// Vector master for Relay's original down-arrow and receiving tray.
@main
struct MakeRelayIcon {
    static func main() throws {
        let output = URL(fileURLWithPath: CommandLine.arguments[1])
        // PNG representations at standard and Retina sizes, as tagged ICNS chunks.
        let representations = [
            ("icp4", 16), ("ic11", 32), ("icp5", 32), ("ic12", 64), ("ic07", 128),
            ("ic13", 256), ("ic08", 256), ("ic14", 512), ("ic09", 512), ("ic10", 1024)
        ]
        var variants = [Int: Data]()
        var chunks = Data()
        for (tag, size) in representations {
            let png = try variants[size] ?? draw(size)
            variants[size] = png
            chunks.append(contentsOf: tag.utf8)
            appendLength(png.count + 8, to: &chunks)
            chunks.append(png)
        }
        var icon = Data("icns".utf8)
        appendLength(chunks.count + 8, to: &icon)
        icon.append(chunks)
        try icon.write(to: output, options: .atomic)
        if CommandLine.arguments.count > 2, let preview = variants[512] {
            try preview.write(to: URL(fileURLWithPath: CommandLine.arguments[2]), options: .atomic)
        }
    }

    private static func appendLength(_ length: Int, to data: inout Data) {
        var value = UInt32(length).bigEndian
        withUnsafeBytes(of: &value) { data.append(contentsOf: $0) }
    }

    private static func draw(_ size: Int) throws -> Data {
        let colorSpace = CGColorSpace(name: CGColorSpace.sRGB)!
        let context = CGContext(data: nil, width: size, height: size, bitsPerComponent: 8,
                                bytesPerRow: 0, space: colorSpace,
                                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
        context.scaleBy(x: CGFloat(size) / 1024, y: CGFloat(size) / 1024)

        context.setFillColor(CGColor(red: 31 / 255, green: 41 / 255, blue: 67 / 255, alpha: 1))
        context.addPath(CGPath(roundedRect: CGRect(x: 96, y: 96, width: 832, height: 832),
                               cornerWidth: 183, cornerHeight: 183, transform: nil))
        context.fillPath()

        context.setLineWidth(62)
        context.setLineCap(.round)
        context.setLineJoin(.round)
        context.setStrokeColor(CGColor(red: 142 / 255, green: 165 / 255, blue: 255 / 255, alpha: 1))
        context.move(to: CGPoint(x: 331, y: 417))
        context.addLine(to: CGPoint(x: 331, y: 322))
        context.addQuadCurve(to: CGPoint(x: 377, y: 276), control: CGPoint(x: 331, y: 276))
        context.addLine(to: CGPoint(x: 647, y: 276))
        context.addQuadCurve(to: CGPoint(x: 693, y: 322), control: CGPoint(x: 693, y: 276))
        context.addLine(to: CGPoint(x: 693, y: 417))
        context.strokePath()

        context.setStrokeColor(CGColor(red: 249 / 255, green: 250 / 255, blue: 255 / 255, alpha: 1))
        context.move(to: CGPoint(x: 512, y: 738))
        context.addLine(to: CGPoint(x: 512, y: 439))
        context.move(to: CGPoint(x: 408, y: 543))
        context.addLine(to: CGPoint(x: 512, y: 439))
        context.addLine(to: CGPoint(x: 616, y: 543))
        context.strokePath()

        let png = NSMutableData()
        guard let image = context.makeImage(),
              let destination = CGImageDestinationCreateWithData(png, UTType.png.identifier as CFString, 1, nil)
        else { throw CocoaError(.fileWriteUnknown) }
        CGImageDestinationAddImage(destination, image, nil)
        guard CGImageDestinationFinalize(destination) else { throw CocoaError(.fileWriteUnknown) }
        return png as Data
    }
}
