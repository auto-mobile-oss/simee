// Bazel only: SwiftPM generates `Bundle.module` for CtrlProxyTests' `.copy("Fixtures")` resource.
// Under Bazel the test runs in its runfiles tree, where the fixtures sit beside the sources, so
// the bundle is that directory (a flat bundle: `Fixtures/...` resolves below it).
import Foundation

extension Bundle {
    static let module: Bundle = {
        let directory = FileManager.default.currentDirectoryPath + "/ondevice/ios/control-proxy/Tests/CtrlProxyTests"
        guard let bundle = Bundle(path: directory) else {
            fatalError("CtrlProxyTests' fixtures are missing from the runfiles: \(directory)")
        }
        return bundle
    }()
}
