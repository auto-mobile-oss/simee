// The app that ios-first-frame.sh starts both ways: a green Metal layer over the whole window with labels on it. It says on stdout
// when its first frame is drawn, by a clock that the Mac's own programs read the same. Nothing here knows which way it was started.
import Metal
import QuartzCore
import UIKit

final class Drawn: UIView {
    override class var layerClass: AnyClass { CAMetalLayer.self }

    /// Draws the layer's first frame and waits until the GPU has done it. The answer is what went wrong.
    func draw() -> String? {
        guard let layer = layer as? CAMetalLayer, let device = MTLCreateSystemDefaultDevice(), let queue = device.makeCommandQueue()
        else { return "no GPU" }
        layer.device = device
        layer.framebufferOnly = false
        layer.contentsScale = UIScreen.main.scale
        layer.drawableSize = CGSize(width: bounds.width * layer.contentsScale, height: bounds.height * layer.contentsScale)
        do {
            guard let library = device.makeDefaultLibrary() else { return "no shaders in the app" }
            let how = MTLRenderPipelineDescriptor()
            how.vertexFunction = library.makeFunction(name: "corner")
            how.fragmentFunction = library.makeFunction(name: "green")
            how.colorAttachments[0].pixelFormat = layer.pixelFormat
            let pipeline = try device.makeRenderPipelineState(descriptor: how)
            let pass = MTLRenderPassDescriptor()
            guard let drawable = layer.nextDrawable(), let pixel = device.makeBuffer(length: 256, options: .storageModeShared),
                let commands = queue.makeCommandBuffer()
            else { return "nothing to draw into" }
            pass.colorAttachments[0].texture = drawable.texture
            pass.colorAttachments[0].loadAction = .clear
            pass.colorAttachments[0].storeAction = .store
            guard let render = commands.makeRenderCommandEncoder(descriptor: pass) else { return "no encoder" }
            render.setRenderPipelineState(pipeline)
            render.drawPrimitives(type: .triangle, vertexStart: 0, vertexCount: 3)
            render.endEncoding()
            guard let copy = commands.makeBlitCommandEncoder() else { return "no encoder" }
            let middle = MTLOrigin(x: drawable.texture.width / 2, y: drawable.texture.height / 2, z: 0)
            copy.copy(
                from: drawable.texture, sourceSlice: 0, sourceLevel: 0, sourceOrigin: middle, sourceSize: MTLSize(width: 1, height: 1, depth: 1),
                to: pixel, destinationOffset: 0, destinationBytesPerRow: 256, destinationBytesPerImage: 256)
            copy.endEncoding()
            commands.present(drawable)
            commands.commit()
            commands.waitUntilCompleted()
            if commands.status != .completed { return "the GPU didn't draw it" }
            let bgra = pixel.contents().bindMemory(to: UInt8.self, capacity: 4)
            return (bgra[0], bgra[1], bgra[2]) == (0, 255, 0) ? nil : "the middle isn't green"
        } catch {
            return "\(error)"
        }
    }
}

final class Screen: UIViewController {
    private var drawn = false

    override func loadView() { view = Drawn() }

    override func viewDidLoad() {
        let rows = UIStackView(arrangedSubviews: (1...12).map { i in
            let label = UILabel()
            label.text = "Row \(i) of the first frame"
            label.font = .preferredFont(forTextStyle: .body)
            return label
        })
        rows.axis = .vertical
        rows.frame = CGRect(x: 20, y: 80, width: 300, height: 260)
        view.addSubview(rows)
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        if drawn { return }
        drawn = true
        // The labels are laid out, drawn and handed over; then the layer below them.
        CATransaction.flush()
        let wrong = (view as? Drawn)?.draw()
        let now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW)
        let size = UIScreen.main.nativeBounds.size
        let line = "first-frame ns=\(now) own_ms=\(sinceStart()) screen=\(Int(size.width))x\(Int(size.height)) wrong=\(wrong ?? "")\n"
        FileHandle.standardOutput.write(Data(line.utf8))
    }

    /// Milliseconds since this process was made.
    private func sinceStart() -> Int {
        var name = [CTL_KERN, KERN_PROC, KERN_PROC_PID, getpid()]
        var me = kinfo_proc()
        var size = MemoryLayout<kinfo_proc>.stride
        var now = timeval()
        guard sysctl(&name, 4, &me, &size, nil, 0) == 0, gettimeofday(&now, nil) == 0 else { return -1 }
        let then = me.kp_proc.p_starttime
        return (now.tv_sec - then.tv_sec) * 1000 + Int(now.tv_usec - then.tv_usec) / 1000
    }
}

@objc(FirstFrameScene) final class Scene: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?

    func scene(_ scene: UIScene, willConnectTo session: UISceneSession, options: UIScene.ConnectionOptions) {
        guard let scene = scene as? UIWindowScene else { return }
        window = UIWindow(windowScene: scene)
        window?.rootViewController = Screen()
        window?.makeKeyAndVisible()
    }
}

@main final class App: UIResponder, UIApplicationDelegate {}
