// Step 2: UIKit and SwiftUI with no UIApplication: lay out one small view, draw it to a PNG.
import SwiftUI
import UIKit

struct Card: View {
  var body: some View {
    VStack(spacing: 12) {
      Text("Host iOS").font(.title).bold()
      Text("no simulator booted").foregroundStyle(.secondary)
      HStack { Circle().fill(.red); RoundedRectangle(cornerRadius: 8).fill(.blue) }.frame(height: 40)
      Image(systemName: "star.fill").foregroundStyle(.orange)
    }.padding().frame(width: 260, height: 200).background(.white)
  }
}
func say(_ s: String) { FileHandle.standardError.write(Data((s + "\n").utf8)) }

@main struct Main {
  @MainActor static func main() {
    let out = CommandLine.arguments[1]
    let which = CommandLine.arguments.count > 2 ? CommandLine.arguments[2] : "all"
    say("system \(ProcessInfo.processInfo.operatingSystemVersionString)")
    if which == "pause" { sleep(60) }
    if which != "swiftui" {
      // UIKit text and shapes, through CoreGraphics.
      let f = UIGraphicsImageRendererFormat(); f.scale = 2
      let label = UILabel(frame: CGRect(x: 10, y: 10, width: 200, height: 40))
      label.text = "UIKit label"; label.textColor = .black
      let v = UIView(frame: CGRect(x: 0, y: 0, width: 220, height: 60)); v.backgroundColor = .yellow
      v.addSubview(label); v.layoutIfNeeded()
      let img = UIGraphicsImageRenderer(size: v.bounds.size, format: f).image { v.layer.render(in: $0.cgContext) }
      try! img.pngData()!.write(to: URL(fileURLWithPath: out + "/uikit.png")); say("uikit.png")
    }
    if which != "uikit" {
      let r = ImageRenderer(content: Card()); r.scale = 2
      guard let i = r.uiImage else { say("no SwiftUI image"); exit(3) }
      try! i.pngData()!.write(to: URL(fileURLWithPath: out + "/swiftui.png")); say("swiftui.png \(i.size)")
    }
  }
}
