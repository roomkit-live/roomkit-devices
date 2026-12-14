import AVFoundation
import Foundation

/// Read only the installed RoomKit device. Never select the system default.
@main
final class VerifyCamera: NSObject, AVCaptureVideoDataOutputSampleBufferDelegate {
    private var pattern = PatternMotion()
    private let feed = CommandLine.arguments.contains("--feed")
    private var sawRed = false
    private let motion = DispatchSemaphore(value: 0)

    static func main() {
        let type: AVCaptureDevice.DeviceType
        if #available(macOS 14.0, *) {
            type = .external
        } else {
            type = .externalUnknown
        }
        let discovery = AVCaptureDevice.DiscoverySession(
            deviceTypes: [type], mediaType: .video, position: .unspecified)
        guard
            let camera = discovery.devices.first(where: {
                $0.localizedName == "RoomKit Camera" && UUID(uuidString: $0.uniqueID) == CameraDevice.id
            })
        else {
            print("RoomKit Camera is not visible to AVFoundation.")
            exit(1)
        }
        print("Found RoomKit Camera (\(camera.uniqueID))")
        guard CommandLine.arguments.contains("--verify") else { return }
        Task.detached {
            guard await AVCaptureDevice.requestAccess(for: .video) else {
                print(
                    "Camera access was denied. Allow camera access for the calling app in System Settings."
                )
                exit(1)
            }
            do {
                try VerifyCamera().check(camera)
                print("Verified 1280 × 720 frames from RoomKit Camera.")
                exit(0)
            } catch {
                print("Capture failed: \(error)")
                exit(1)
            }
        }
        dispatchMain()
    }

    enum Failure: Error { case inputUnavailable, outputUnavailable, noMovingPattern, missingRedAndBlue }

    private func check(_ camera: AVCaptureDevice) throws {
        let session = AVCaptureSession()
        let input = try AVCaptureDeviceInput(device: camera)
        guard session.canAddInput(input) else { throw Failure.inputUnavailable }
        session.addInput(input)
        if session.canSetSessionPreset(.hd1280x720) { session.sessionPreset = .hd1280x720 }
        let output = AVCaptureVideoDataOutput()
        output.videoSettings = [
            kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA
        ]
        output.alwaysDiscardsLateVideoFrames = true
        output.setSampleBufferDelegate(self, queue: DispatchQueue(label: "camera.verify"))
        guard session.canAddOutput(output) else { throw Failure.outputUnavailable }
        session.addOutput(output)
        session.startRunning()
        defer { session.stopRunning() }
        guard motion.wait(timeout: .now() + 5) == .success else {
            throw feed ? Failure.missingRedAndBlue : Failure.noMovingPattern
        }
    }

    func captureOutput(
        _ output: AVCaptureOutput, didOutput sample: CMSampleBuffer,
        from connection: AVCaptureConnection
    ) {
        if !feed {
            if pattern.detect(in: sample) { motion.signal() }
            return
        }
        // Integration test. Both colors must arrive on the installed device,
        // in sequence. The built-in test card has neither color at the center.
        guard let buffer = CMSampleBufferGetImageBuffer(sample),
            CVPixelBufferGetWidth(buffer) == 1280, CVPixelBufferGetHeight(buffer) == 720,
            CVPixelBufferGetPixelFormatType(buffer) == kCVPixelFormatType_32BGRA,
            CVPixelBufferLockBaseAddress(buffer, .readOnly) == kCVReturnSuccess
        else { return }
        defer { CVPixelBufferUnlockBaseAddress(buffer, .readOnly) }
        guard let base = CVPixelBufferGetBaseAddress(buffer) else { return }
        let offset = 360 * CVPixelBufferGetBytesPerRow(buffer) + 640 * 4
        let pixel = base.load(fromByteOffset: offset, as: UInt32.self)
        if pixel & 0xffffff == 0xff0000 { sawRed = true }
        if sawRed && pixel & 0xffffff == 0x0000ff { motion.signal() }
    }
}
