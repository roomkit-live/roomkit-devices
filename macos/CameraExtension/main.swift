import CoreMediaIO
import Foundation
import os

do {
    let source = try CameraProvider(frames: CameraFrames())
    CMIOExtensionProvider.startService(provider: source.provider)
    withExtendedLifetime(source) { CFRunLoopRun() }
} catch {
    Logger(subsystem: "com.roomkit.devices.camera", category: "service")
        .error("Camera startup failed: \\(String(describing: error), privacy: .public)")
    exit(EXIT_FAILURE)
}
