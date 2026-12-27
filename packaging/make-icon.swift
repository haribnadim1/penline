// Draws the app icon. Usage: swift make-icon.swift out.png   (1024 x 1024)
import AppKit

let size = 1024
let ctx = CGContext(data: nil, width: size, height: size, bitsPerComponent: 8, bytesPerRow: 0,
                    space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
func color(_ hex: Int) -> CGColor {
    CGColor(srgbRed: CGFloat(hex >> 16 & 255) / 255, green: CGFloat(hex >> 8 & 255) / 255, blue: CGFloat(hex & 255) / 255, alpha: 1)
}
func p(_ x: CGFloat, _ y: CGFloat) -> CGPoint { CGPoint(x: x, y: y) }

// Standard macOS grid: 824 pt body with 100 pt margins.
let body = CGRect(x: 100, y: 100, width: 824, height: 824)
ctx.addPath(CGPath(roundedRect: body, cornerWidth: 185, cornerHeight: 185, transform: nil))
ctx.clip()
ctx.setFillColor(color(0xF1EBDC))
ctx.fill(body)

// Chart paper ruling.
ctx.setStrokeColor(color(0xD5CBB4))
ctx.setLineWidth(6)
for y in stride(from: 237.0, through: 787.0, by: 110) { ctx.strokeLineSegments(between: [p(100, y), p(924, y)]) }

// Ink trace, ending under the pen.
let tip = p(640, 545)
ctx.setStrokeColor(color(0x1F2A37))
ctx.setLineWidth(36)
ctx.setLineCap(.round)
ctx.setLineJoin(.round)
// Slow drift, not a heartbeat: this is a load chart.
ctx.move(to: p(60, 330))
ctx.addCurve(to: p(270, 380), control1: p(140, 330), control2: p(190, 390))
ctx.addCurve(to: p(430, 660), control1: p(350, 370), control2: p(350, 660))
ctx.addCurve(to: p(tip.x + 20, tip.y), control1: p(520, 660), control2: p(530, tip.y))
ctx.strokePath()

// Pen: comes in from the right edge, point on the trace.
ctx.setFillColor(color(0xD8412B))
ctx.addLines(between: [tip, p(760, 610), p(960, 610), p(960, 480), p(760, 480)])
ctx.closePath()
ctx.fillPath()

let png = NSBitmapImageRep(cgImage: ctx.makeImage()!).representation(using: .png, properties: [:])!
try! png.write(to: URL(fileURLWithPath: CommandLine.arguments[1]))
