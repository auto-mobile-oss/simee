// A SwiftUI fixture for docs/research/ios-screen-identity.md: tabs, a typed NavigationStack path
// with the same view pushed twice with different data, a screen with no title, a sheet and a
// full-screen cover. Launched with SCREENID_SCRIPT=1 it walks itself through them, one step every
// 1.5 s, so a run needs no taps. Build: ./build.sh (beside this file).
import SwiftUI

enum Route: Hashable {
    case item(Int)
    case untitled
}

final class Script: ObservableObject {
    @Published var tab = 0
    @Published var path: [Route] = []
    @Published var sheet = false
    @Published var cover = false

    func run() {
        let steps: [() -> Void] = [
            { self.path.append(.item(1)) },
            { self.path.append(.item(2)) },
            { self.path.append(.untitled) },
            { self.path.removeLast() },
            { self.path.removeAll() },
            { self.sheet = true },
            { self.sheet = false },
            { self.cover = true },
            { self.cover = false },
            { self.tab = 1 },
            { self.tab = 0 },
        ]
        for (i, step) in steps.enumerated() {
            DispatchQueue.main.asyncAfter(deadline: .now() + 2.0 + 1.5 * Double(i), execute: step)
        }
    }
}

struct ItemView: View {
    let id: Int
    var body: some View { Text("Item \(id)").navigationTitle("Item") }
}

struct UntitledView: View {
    var body: some View { Text("No title here") }
}

struct ListTab: View {
    @EnvironmentObject var script: Script
    var body: some View {
        NavigationStack(path: $script.path) {
            List {
                NavigationLink("One", value: Route.item(1))
                NavigationLink("Two", value: Route.item(2))
            }
            .navigationTitle("List")
            .navigationDestination(for: Route.self) { route in
                switch route {
                case .item(let id): ItemView(id: id)
                case .untitled: UntitledView()
                }
            }
        }
    }
}

struct OtherTab: View {
    var body: some View { NavigationStack { Text("Other").navigationTitle("Other") } }
}

struct SheetView: View {
    var body: some View { Text("Sheet") }
}

struct CoverView: View {
    var body: some View { Text("Cover") }
}

struct RootView: View {
    @EnvironmentObject var script: Script
    var body: some View {
        TabView(selection: $script.tab) {
            ListTab().tabItem { Label("List", systemImage: "list.bullet") }.tag(0)
            OtherTab().tabItem { Label("Other", systemImage: "star") }.tag(1)
        }
        .sheet(isPresented: $script.sheet) { SheetView() }
        .fullScreenCover(isPresented: $script.cover) { CoverView() }
    }
}

@main
struct ScreenIdSwiftUIApp: App {
    @StateObject var script = Script()
    var body: some Scene {
        WindowGroup {
            RootView().environmentObject(script).onAppear {
                if ProcessInfo.processInfo.environment["SCREENID_SCRIPT"] == "1" { script.run() }
            }
        }
    }
}
