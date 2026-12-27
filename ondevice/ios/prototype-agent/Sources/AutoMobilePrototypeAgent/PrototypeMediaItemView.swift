#if canImport(UIKit)
    import SwiftUI
    import UIKit

    /// Decoded device media items (#4055), upright and no larger than a screen needs.
    @MainActor
    enum PrototypeMediaPictures {
        private nonisolated static let pixels = 2048
        private static let cache: NSCache<NSURL, UIImage> = {
            let cache = NSCache<NSURL, UIImage>()
            cache.totalCostLimit = 64 * 1024 * 1024
            return cache
        }()

        static func cached(_ file: URL) -> UIImage? { cache.object(forKey: file as NSURL) }

        static func load(_ file: URL) async -> UIImage? {
            if let image = cached(file) { return image }
            let decoded = await Task.detached { PrototypeMediaProbe.picture(file, pixels: pixels) }.value
            guard let decoded else { return nil }
            let image = UIImage(cgImage: decoded)
            cache.setObject(image, forKey: file as NSURL, cost: decoded.bytesPerRow * decoded.height)
            return image
        }
    }

    /// Draws the picture in `file` once it is decoded, `placeholder` until then.
    struct PrototypeMediaPicture<Content: View, Placeholder: View>: View {
        let file: URL
        @ViewBuilder let content: (UIImage) -> Content
        @ViewBuilder let placeholder: Placeholder
        @State private var loaded: (file: URL, image: UIImage)?

        var body: some View {
            Group {
                if let image = loaded.flatMap({ $0.file == file ? $0.image : nil })
                    ?? PrototypeMediaPictures.cached(file)
                {
                    content(image)
                } else {
                    placeholder
                }
            }
            .task(id: file) {
                if let image = await PrototypeMediaPictures.load(file) { loaded = (file, image) }
            }
        }
    }
#endif
