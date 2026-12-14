import SwiftUI
import SystemExtensions

/// Requests and delegate callbacks all run on the main queue. Keep the request
/// alive while the user grants approval in System Settings.
final class ExtensionManager: NSObject, ObservableObject, OSSystemExtensionRequestDelegate {
    static let identifier = "com.roomkit.devices.camera"
    @Published private(set) var status = "Checking the camera extension…"
    @Published private(set) var enabled = false
    @Published private(set) var busy = false
    private var pending: OSSystemExtensionRequest?
    private var removing = false

    func refresh() {
        guard !busy else { return }
        submit(.propertiesRequest(forExtensionWithIdentifier: Self.identifier, queue: .main))
    }

    func change(install: Bool) {
        guard !busy else { return }
        removing = !install
        status = install ? "Requesting activation…" : "Requesting deactivation…"
        submit(
            install
                ? .activationRequest(forExtensionWithIdentifier: Self.identifier, queue: .main)
                : .deactivationRequest(forExtensionWithIdentifier: Self.identifier, queue: .main))
    }

    private func submit(_ request: OSSystemExtensionRequest) {
        busy = true
        pending = request
        request.delegate = self
        OSSystemExtensionManager.shared.submitRequest(request)
    }

    private func finish(_ message: String) {
        pending = nil
        busy = false
        status = message
    }

    func request(
        _ request: OSSystemExtensionRequest, foundProperties properties: [OSSystemExtensionProperties]
    ) {
        guard request === pending else { return }
        enabled = properties.contains { $0.isEnabled && !$0.isUninstalling }
        if properties.contains(where: { $0.isAwaitingUserApproval }) {
            finish("Allow RoomKit Devices in System Settings, then check again.")
        } else if enabled {
            finish("Enabled. Select RoomKit Camera in the video settings of your call.")
        } else if properties.contains(where: { $0.isUninstalling }) {
            finish("Removal pending. macOS may need a restart.")
        } else {
            finish("Install the camera extension to add RoomKit Camera to your video apps.")
        }
    }

    func requestNeedsUserApproval(_ request: OSSystemExtensionRequest) {
        status =
            "Allow RoomKit Devices in System Settings. Keep this window open until approval completes."
    }

    func request(
        _ request: OSSystemExtensionRequest,
        actionForReplacingExtension existing: OSSystemExtensionProperties,
        withExtension replacement: OSSystemExtensionProperties
    )
        -> OSSystemExtensionRequest.ReplacementAction
    {
        replacement.bundleVersion.compare(existing.bundleVersion, options: .numeric) == .orderedAscending
            ? .cancel : .replace
    }

    func request(
        _ request: OSSystemExtensionRequest, didFinishWithResult result: OSSystemExtensionRequest.Result
    ) {
        guard request === pending else { return }
        if result == .willCompleteAfterReboot {
            finish("Restart your Mac to complete the change.")
        } else {
            enabled = !removing
            finish(removing ? "Camera removed." : "Enabled. Select RoomKit Camera in your video app.")
        }
    }

    func request(_ request: OSSystemExtensionRequest, didFailWithError error: Error) {
        guard request === pending else { return }
        let detail = error as NSError
        finish("\(detail.localizedDescription) (\(detail.domain) \(detail.code))")
    }
}

@main
struct RoomKitDevices: App {
    @StateObject private var manager = ExtensionManager()

    var body: some Scene {
        WindowGroup {
            VStack(alignment: .leading, spacing: 18) {
                HStack(spacing: 12) {
                    Image(systemName: "video.fill")
                        .font(.system(size: 26)).foregroundColor(.accentColor)
                    VStack(alignment: .leading, spacing: 3) {
                        Text("RoomKit Camera").font(.title2.bold())
                        Text("Virtual camera  ·  1280 × 720  ·  30 fps").foregroundColor(.secondary)
                    }
                    Spacer()
                    if manager.busy { ProgressView().controlSize(.small) }
                }
                Divider()
                Text(manager.status).textSelection(.enabled)
                    .frame(minHeight: 42, alignment: .topLeading)
                Text("The camera generates moving color bars. It never opens your webcam or microphone.")
                    .font(.callout).foregroundColor(.secondary)
                HStack {
                    Button("Check status") { manager.refresh() }
                    Spacer()
                    Button("Remove") { manager.change(install: false) }.disabled(!manager.enabled)
                    Button(manager.enabled ? "Update" : "Install") { manager.change(install: true) }
                        .keyboardShortcut(.defaultAction)
                }
                .disabled(manager.busy)
            }
            .frame(width: 410)
            .padding(24)
            .fixedSize()
            .onAppear { manager.refresh() }
        }
        .windowStyle(.hiddenTitleBar)
        .commands { CommandGroup(replacing: .newItem) {} }
    }
}
