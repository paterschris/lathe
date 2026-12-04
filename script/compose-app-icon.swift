// compose-app-icon.swift <out.png> <canvas px> <tile fraction> <top colour> <bottom colour> <layer.png>...
//
// Draws a flat app icon tile for Windows, Linux and the macOS PNG fallback:
// the channel's background gradient (no macOS glass rim) with the Blender
// layers on top. Colours are hex RGB like 3E3331. The gradient reaches the
// bottom colour at 90% of the height, matching the dark fill in AppIcon.icon.
import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

let arguments = CommandLine.arguments
guard arguments.count >= 7,
      let size = Int(arguments[2]),
      let fraction = Double(arguments[3]),
      let top = UInt32(arguments[4], radix: 16),
      let bottom = UInt32(arguments[5], radix: 16)
else {
    fputs("usage: compose-app-icon out.png px fraction top-hex bottom-hex layers...\n", stderr)
    exit(2)
}

let colorSpace = CGColorSpace(name: CGColorSpace.sRGB)!
guard let context = CGContext(
    data: nil, width: size, height: size, bitsPerComponent: 8, bytesPerRow: 0, space: colorSpace,
    bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
else {
    fputs("can't create a \(size)px canvas\n", stderr)
    exit(1)
}
context.interpolationQuality = .high

func color(_ hex: UInt32) -> CGColor {
    CGColor(colorSpace: colorSpace, components: [
        CGFloat((hex >> 16) & 255) / 255, CGFloat((hex >> 8) & 255) / 255, CGFloat(hex & 255) / 255, 1,
    ])!
}

let side = Double(size) * fraction
let offset = (Double(size) - side) / 2
let tile = CGRect(x: offset, y: offset, width: side, height: side)

context.saveGState()
context.addPath(CGPath(roundedRect: tile, cornerWidth: side * 0.225, cornerHeight: side * 0.225, transform: nil))
context.clip()
let gradient = CGGradient(colorsSpace: colorSpace, colors: [color(top), color(bottom)] as CFArray, locations: [0, 1])!
context.drawLinearGradient(
    gradient, start: CGPoint(x: tile.midX, y: tile.maxY), end: CGPoint(x: tile.midX, y: tile.maxY - side * 0.9),
    options: [.drawsAfterEndLocation])
for path in arguments[6...] {
    guard let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, nil),
          let image = CGImageSourceCreateImageAtIndex(source, 0, nil)
    else {
        fputs("can't read \(path)\n", stderr)
        exit(1)
    }
    context.draw(image, in: tile)
}
context.restoreGState()

guard let image = context.makeImage(),
      let destination = CGImageDestinationCreateWithURL(
          URL(fileURLWithPath: arguments[1]) as CFURL, UTType.png.identifier as CFString, 1, nil)
else {
    fputs("can't write \(arguments[1])\n", stderr)
    exit(1)
}
CGImageDestinationAddImage(destination, image, nil)
exit(CGImageDestinationFinalize(destination) ? 0 : 1)
