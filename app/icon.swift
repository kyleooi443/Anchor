// Draws the app icon and the menu bar icon: swift icon.swift <app.png> <tray.png>
import AppKit

func png(_ size: Int, _ path: String, _ draw: (CGContext) -> Void) {
    let context = CGContext(data: nil, width: size, height: size, bitsPerComponent: 8, bytesPerRow: 0,
        space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    draw(context)
    let image = NSBitmapImageRep(cgImage: context.makeImage()!)
    try! image.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: path))
}

// Drawn in a 100 x 100 box, y up.
func anchor(_ c: CGContext, width: CGFloat) {
    c.setLineWidth(width)
    c.setLineCap(.round)
    c.setLineJoin(.round)
    c.strokeEllipse(in: CGRect(x: 40, y: 74, width: 20, height: 20)) // ring
    c.move(to: CGPoint(x: 50, y: 74)); c.addLine(to: CGPoint(x: 50, y: 8)) // shank
    c.move(to: CGPoint(x: 33, y: 60)); c.addLine(to: CGPoint(x: 67, y: 60)) // stock
    c.move(to: CGPoint(x: 12, y: 40)) // arms
    c.addCurve(to: CGPoint(x: 50, y: 8), control1: CGPoint(x: 13, y: 20), control2: CGPoint(x: 30, y: 8))
    c.addCurve(to: CGPoint(x: 88, y: 40), control1: CGPoint(x: 70, y: 8), control2: CGPoint(x: 87, y: 20))
    c.move(to: CGPoint(x: 4, y: 30)); c.addLine(to: CGPoint(x: 12, y: 42)); c.addLine(to: CGPoint(x: 23, y: 33)) // flukes
    c.move(to: CGPoint(x: 77, y: 33)); c.addLine(to: CGPoint(x: 88, y: 42)); c.addLine(to: CGPoint(x: 96, y: 30))
    c.strokePath()
}

png(1024, CommandLine.arguments[1]) { c in
    // Apple's icon grid: an 824-point shape centred in 1024.
    let shape = CGPath(roundedRect: CGRect(x: 100, y: 100, width: 824, height: 824), cornerWidth: 186, cornerHeight: 186, transform: nil)
    c.saveGState()
    c.setShadow(offset: CGSize(width: 0, height: -10), blur: 24, color: CGColor(gray: 0, alpha: 0.3))
    c.addPath(shape); c.setFillColor(CGColor(srgbRed: 0, green: 0.4, blue: 0.9, alpha: 1)); c.fillPath()
    c.restoreGState()
    c.saveGState()
    c.addPath(shape); c.clip()
    let colors = [CGColor(srgbRed: 0.25, green: 0.65, blue: 1, alpha: 1), CGColor(srgbRed: 0, green: 0.33, blue: 0.84, alpha: 1)]
    let gradient = CGGradient(colorsSpace: CGColorSpace(name: CGColorSpace.sRGB)!, colors: colors as CFArray, locations: [0, 1])!
    c.drawLinearGradient(gradient, start: CGPoint(x: 512, y: 924), end: CGPoint(x: 512, y: 100), options: [])
    c.restoreGState()
    c.setStrokeColor(CGColor(gray: 1, alpha: 1))
    c.translateBy(x: 272, y: 268); c.scaleBy(x: 4.8, y: 4.8)
    anchor(c, width: 8.5)
}
png(44, CommandLine.arguments[2]) { c in
    c.setStrokeColor(CGColor(gray: 0, alpha: 1))
    c.translateBy(x: 5, y: 4); c.scaleBy(x: 0.34, y: 0.36)
    anchor(c, width: 9)
}
