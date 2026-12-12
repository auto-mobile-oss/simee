// The XCUITest baseline for #1841: does XCTest's own long-press-and-drag move a home-screen icon,
// and what does that gesture look like to an app? Parameters come from the environment
// (`TEST_RUNNER_<name>` on the xcodebuild command line; see run.sh):
//
//   ICONLIFT_ICON   the app icon to drag, by its label (default: the first hittable app icon)
//   ICONLIFT_HOLD   seconds pressed before the drag (default 1.0)
//   ICONLIFT_DX/DY  where to drop it, as a fraction of the screen (default 0.75, 0.45)
//   ICONLIFT_VELOCITY  drag speed in points per second (default: XCTest's own, `.default`)
//   ICONLIFT_RELEASE   seconds held on the target before lifting (default 0)
//   ICONLIFT_EDIT   1: enter the home screen's edit mode first (long press, Edit Home Screen)

import XCTest

final class IconLiftUITests: XCTestCase {
    private let env = ProcessInfo.processInfo.environment
    private var hold: TimeInterval { env["ICONLIFT_HOLD"].flatMap(Double.init) ?? 1.0 }
    private var drop: CGVector {
        CGVector(dx: env["ICONLIFT_DX"].flatMap(Double.init) ?? 0.75, dy: env["ICONLIFT_DY"].flatMap(Double.init) ?? 0.45)
    }

    private var velocity: XCUIGestureVelocity {
        env["ICONLIFT_VELOCITY"].flatMap(Double.init).map { XCUIGestureVelocity(CGFloat($0)) } ?? .default
    }
    private var release: TimeInterval { env["ICONLIFT_RELEASE"].flatMap(Double.init) ?? 0 }

    override func setUp() {
        continueAfterFailure = false
    }

    /// Long-presses a home-screen icon and drags it to another place on the page; passes when the
    /// page's icons change order. Prints the page's layout before and after and the times.
    func testDragHomeScreenIcon() throws {
        let springboard = XCUIApplication(bundleIdentifier: "com.apple.springboard")
        XCUIDevice.shared.press(.home)
        XCTAssertTrue(springboard.wait(for: .runningForeground, timeout: 10))
        // iOS 27.2's keyboard tip sheet, which a context menu can bring up (#1841's side note).
        let tip = springboard.buttons["Continue"]
        if tip.exists && tip.isHittable { tip.tap() }
        // An app icon, not a widget of the same name: widgets are icons too, and larger.
        let isAppIcon = { (e: XCUIElement) in e.exists && e.isHittable && e.frame.width < 100 }
        let query = env["ICONLIFT_ICON"].flatMap { $0.isEmpty ? nil : $0 }.map { springboard.icons.matching(identifier: $0) } ?? springboard.icons
        _ = query.firstMatch.waitForExistence(timeout: 10)
        guard let icon = query.allElementsBoundByIndex.first(where: isAppIcon) else {
            return XCTFail("no app icon to drag")
        }
        let label = icon.label
        let before = icon.frame
        let layoutBefore = Self.layout(springboard)
        print("ICONLIFT layout before: \(layoutBefore)")
        let screen = springboard.windows.firstMatch.frame
        print("ICONLIFT icon=\(label) before=\(before) screen=\(screen) hold=\(hold) drop=\(drop)"
            + " velocity=\(velocity.rawValue) release=\(release) edit=\(env["ICONLIFT_EDIT"] ?? "0")")
        if env["ICONLIFT_EDIT"] == "1" {
            icon.press(forDuration: 1.0)
            let edit = springboard.buttons["Edit Home Screen"]
            XCTAssertTrue(edit.waitForExistence(timeout: 5), "no Edit Home Screen in the context menu")
            edit.tap()
            Thread.sleep(forTimeInterval: 1)
        }

        let start = icon.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5))
        let target = springboard.coordinate(withNormalizedOffset: drop)
        let t0 = Date()
        start.press(forDuration: hold, thenDragTo: target, withVelocity: velocity, thenHoldForDuration: release)
        print("ICONLIFT gesture took \(Date().timeIntervalSince(t0)) s")

        // Leave the edit mode (jiggle) a successful drag leaves the home screen in.
        Thread.sleep(forTimeInterval: 1)
        let layoutAfter = Self.layout(springboard)
        print("ICONLIFT layout after: \(layoutAfter)")
        let after = layoutAfter.first { $0.label == label }?.origin
        print("ICONLIFT after=\(after.map { "\($0)" } ?? "gone from this page")")
        XCUIDevice.shared.press(.home)
        XCTAssertNotEqual(layoutBefore.map(\.label), layoutAfter.map(\.label), "the page's icons did not change order")
    }

    /// Every app icon on the page on screen in reading order (row by row), with its top-left
    /// corner: icons on other pages lie beyond the screen's edges, and a folder's are smaller.
    private static func layout(_ springboard: XCUIApplication) -> [(label: String, origin: CGPoint)] {
        let screen = springboard.windows.firstMatch.frame
        return springboard.icons.allElementsBoundByIndex
            .filter {
                $0.exists && !$0.label.isEmpty && (40..<100).contains($0.frame.width)
                    && $0.frame.minX >= 0 && $0.frame.maxX <= screen.maxX
            }
            .map { (label: $0.label, origin: $0.frame.origin) }
            .sorted { ($0.origin.y, $0.origin.x) < ($1.origin.y, $1.origin.x) }
    }

    /// The same gesture on the touch probe app, which records every touch it is sent
    /// (Documents/touches.log in the probe's container; run.sh copies it out).
    func testProbeDrag() throws {
        let app = XCUIApplication()
        app.launch()
        let view = app.otherElements["probe"].firstMatch
        let surface = view.waitForExistence(timeout: 10) ? view : app.windows.firstMatch
        let start = surface.coordinate(withNormalizedOffset: CGVector(dx: 0.3, dy: 0.3))
        let target = surface.coordinate(withNormalizedOffset: drop)
        start.press(forDuration: hold, thenDragTo: target, withVelocity: velocity, thenHoldForDuration: release)
        // Let the probe write its log before the app is terminated.
        Thread.sleep(forTimeInterval: 1)
    }
}
