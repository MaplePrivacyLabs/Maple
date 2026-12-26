import SwiftUI

// The native StoreKit tests run here. The UI suite retargets the prebuilt
// Maple app instead, and never launches this host.
@main
struct HarnessHost: App {
    var body: some Scene {
        WindowGroup { Text("Maple StoreKit tests") }
    }
}
