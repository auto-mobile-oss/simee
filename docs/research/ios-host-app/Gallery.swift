// Trial 1's screens, one per kind of drawing, picked with CHILD_SCREEN. Nothing moves unless it says so,
// so a picture outside a simulator can be compared with a screenshot inside one.
import MetalKit
import PhotosUI
import SafariServices
import SwiftUI
import UIKit
import WebKit

struct Backdrop: View { // something to blur
  var body: some View {
    ZStack {
      LinearGradient(colors: [.orange, .pink, .indigo], startPoint: .topLeading, endPoint: .bottomTrailing)
      ForEach(0..<8) { i in Text("Row \(i) behind").font(.title.bold()).foregroundStyle(.white).offset(y: CGFloat(i * 80 - 300)) }
    }.ignoresSafeArea()
  }
}
struct Plain: View {
  @State var on = true
  @State var level = 0.4
  var body: some View {
    NavigationStack {
      Form {
        Section("Controls") { Toggle("Switch", isOn: $on); Slider(value: $level); ProgressView(value: 0.7); Stepper("Stepper", value: .constant(2)) }
        Section("Text") { Text("Body text"); Text("Bold").bold(); Text("مرحبا 你好 😀"); Label("Symbol", systemImage: "heart.fill").foregroundStyle(.red) }
      }.navigationTitle("Plain")
    }
  }
}
struct Effects: View {
  var body: some View {
    VStack(spacing: 28) {
      RoundedRectangle(cornerRadius: 24, style: .continuous).fill(.white).frame(width: 220, height: 90).shadow(radius: 14, y: 8)
      Text("Blurred").font(.largeTitle.bold()).blur(radius: 3)
      Circle().fill(AngularGradient(colors: [.red, .yellow, .green, .blue, .red], center: .center)).frame(width: 120, height: 120)
      Text("MASK").font(.system(size: 70, weight: .black)).foregroundStyle(LinearGradient(colors: [.purple, .cyan], startPoint: .leading, endPoint: .trailing))
      HStack { Color.blue; Color.red.blendMode(.multiply); Color.green.saturation(0.3); Color.orange.hueRotation(.degrees(90)) }.frame(width: 260, height: 50)
      Rectangle().fill(.teal).frame(width: 90, height: 60).rotation3DEffect(.degrees(50), axis: (x: 0, y: 1, z: 0))
    }.frame(maxWidth: .infinity, maxHeight: .infinity).background(Color(white: 0.93))
  }
}
struct Materials: View {
  var body: some View {
    ZStack {
      Backdrop()
      VStack(spacing: 20) {
        Text("ultraThin").frame(width: 280, height: 90).background(.ultraThinMaterial, in: .rect(cornerRadius: 20))
        Text("regular").frame(width: 280, height: 90).background(.regularMaterial, in: .rect(cornerRadius: 20))
        Text("thick").frame(width: 280, height: 90).background(.thickMaterial, in: .rect(cornerRadius: 20))
      }
    }
  }
}
struct Glass: View {
  var body: some View {
    ZStack {
      Backdrop()
      if #available(iOS 26, *) {
        VStack(spacing: 24) {
          Text("Glass").font(.title).padding(30).glassEffect()
          Text("Clear").font(.title).padding(30).glassEffect(.clear)
          Button("Glass button") {}.buttonStyle(.glass)
          Button("Prominent") {}.buttonStyle(.glassProminent)
        }
      }
    }
  }
}
struct MetalScreen: UIViewRepresentable { // a CAMetalLayer the app draws itself
  final class D: NSObject, MTKViewDelegate {
    func mtkView(_ v: MTKView, drawableSizeWillChange s: CGSize) {}
    func draw(in v: MTKView) {
      guard let p = v.currentRenderPassDescriptor, let b = v.device?.makeCommandQueue()?.makeCommandBuffer(), let e = b.makeRenderCommandEncoder(descriptor: p), let d = v.currentDrawable else { return }
      e.endEncoding(); b.present(d); b.commit()
    }
  }
  func makeCoordinator() -> D { D() }
  func makeUIView(context: Context) -> MTKView {
    let v = MTKView(frame: .zero, device: MTLCreateSystemDefaultDevice()); v.clearColor = MTLClearColor(red: 0.1, green: 0.6, blue: 0.9, alpha: 1)
    v.delegate = context.coordinator; return v
  }
  func updateUIView(_ v: MTKView, context: Context) {}
}
struct Moving: View { // where a two-second animation has got to is the question, not the picture
  @State var on = false
  var body: some View {
    VStack(spacing: 40) {
      Button("Animate") { withAnimation(.linear(duration: 2)) { on.toggle() } }
      Rectangle().fill(.blue).frame(width: 60, height: 60).offset(x: on ? 140 : -140)
      TimelineView(.periodic(from: .now, by: 0.1)) { t in Text("\(Int(t.date.timeIntervalSince1970 * 10) % 1000)").monospacedDigit() }
    }
  }
}
@main struct GalleryApp: App {
  var body: some Scene {
    WindowGroup {
      switch ProcessInfo.processInfo.environment["SCREEN"] ?? "plain" {
      case "effects": Effects()
      case "materials": Materials()
      case "glass": Glass()
      case "metal": MetalScreen().frame(width: 300, height: 300)
      case "photo": Asks(PHPickerViewController(configuration: PHPickerConfiguration()))
      case "safari": Asks(SFSafariViewController(url: URL(string: "https://example.invalid")!))
      case "web": Page()
      case "drawn": Drawn().frame(width: 320)
      case "moving": Moving()
      default: Plain()
      }
    }
  }
}

// Text and drawing by UIKit's own means: contents drawn through drawRect:, a label, a text view, a text field.
final class DrawnView: UIView {
    override func draw(_: CGRect) {
        ("drawRect" as NSString).draw(at: CGPoint(x: 4, y: 4), withAttributes: [.font: UIFont.systemFont(ofSize: 24)])
        UIColor.red.setFill()
        UIRectFill(CGRect(x: 4, y: 40, width: 60, height: 8))
    }
}

struct Drawn: UIViewRepresentable {
    func makeUIView(context _: Context) -> UIStackView {
        let drawn = DrawnView()
        drawn.backgroundColor = .clear
        let label = UILabel()
        label.text = "UILabel"
        let text = UITextView()
        text.text = "UITextView, two\nlines of it"
        let field = UITextField()
        field.text = "UITextField"
        field.accessibilityIdentifier = "field"
        field.isAccessibilityElement = true
        let views = [drawn, label, text, field]
        views.forEach { $0.heightAnchor.constraint(equalToConstant: 60).isActive = true }
        let stack = UIStackView(arrangedSubviews: views)
        stack.axis = .vertical
        return stack
    }

    func updateUIView(_: UIStackView, context _: Context) {}
}

/// Shows a screen that another process draws, as soon as it appears.
struct Asks: UIViewControllerRepresentable {
    let screen: UIViewController
    init(_ screen: UIViewController) { self.screen = screen }
    final class Host: UIViewController {
        var screen: UIViewController?
        override func viewDidAppear(_ animated: Bool) {
            super.viewDidAppear(animated)
            if let screen { present(screen, animated: false) }
            screen = nil
        }
    }

    func makeUIViewController(context _: Context) -> Host {
        let host = Host()
        host.screen = screen
        return host
    }

    func updateUIViewController(_: Host, context _: Context) {}
}

struct Page: UIViewRepresentable {
    func makeUIView(context _: Context) -> WKWebView {
        let web = WKWebView()
        web.loadHTMLString("<h1>A page</h1>", baseURL: nil)
        return web
    }

    func updateUIView(_: WKWebView, context _: Context) {}
}
