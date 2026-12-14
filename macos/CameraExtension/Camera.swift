import CoreMediaIO
import Foundation
import IOKit.audio
import os

/// Own every source for the lifetime of the service. Core Media I/O holds weak references.
final class CameraProvider: NSObject, CMIOExtensionProviderSource {
    let camera: CameraDevice
    private(set) lazy var provider = CMIOExtensionProvider(source: self, clientQueue: .main)

    init(frames: CameraFrames) throws {
        camera = CameraDevice(frames: frames)
        super.init()
        try camera.device.addStream(camera.output.stream)
        try provider.addDevice(camera.device)
    }

    var availableProperties: Set<CMIOExtensionProperty> { [.providerManufacturer] }

    func providerProperties(forProperties keys: Set<CMIOExtensionProperty>) throws
        -> CMIOExtensionProviderProperties
    {
        let values = CMIOExtensionProviderProperties(dictionary: [:])
        if keys.contains(.providerManufacturer) { values.manufacturer = "RoomKit" }
        return values
    }

    func setProviderProperties(_ properties: CMIOExtensionProviderProperties) throws {}
    func connect(to client: CMIOExtensionClient) throws {}
    func disconnect(from client: CMIOExtensionClient) {}
}

final class CameraDevice: NSObject, CMIOExtensionDeviceSource {
    // Keep both IDs stable across process launches and extension updates.
    static let id = UUID(uuidString: "B0BF6D04-E3B9-4471-A2EA-A0D28BCEFA19")!
    let output: CameraOutput

    init(frames: CameraFrames) {
        output = CameraOutput(frames: frames)
        super.init()
    }

    private(set) lazy var device = CMIOExtensionDevice(
        localizedName: "RoomKit Camera", deviceID: Self.id, legacyDeviceID: nil, source: self)

    var availableProperties: Set<CMIOExtensionProperty> { [.deviceTransportType, .deviceModel] }

    func deviceProperties(forProperties keys: Set<CMIOExtensionProperty>) throws
        -> CMIOExtensionDeviceProperties
    {
        let values = CMIOExtensionDeviceProperties(dictionary: [:])
        if keys.contains(.deviceTransportType) {
            values.transportType = kIOAudioDeviceTransportTypeVirtual
        }
        if keys.contains(.deviceModel) { values.model = "RoomKit Camera" }
        return values
    }

    func setDeviceProperties(_ properties: CMIOExtensionDeviceProperties) throws {}
}

final class CameraOutput: NSObject, CMIOExtensionStreamSource {
    static let id = UUID(uuidString: "6022E129-C58C-4844-8230-ED02DCEC5389")!
    private(set) lazy var stream = CMIOExtensionStream(
        localizedName: "RoomKit Camera Video", streamID: Self.id, direction: .source,
        clockType: .hostTime, source: self)
    private let frames: CameraFrames
    let formats: [CMIOExtensionStreamFormat]

    init(frames: CameraFrames) {
        self.frames = frames
        formats = [
            CMIOExtensionStreamFormat(
                formatDescription: frames.format, maxFrameDuration: CameraFrames.duration,
                minFrameDuration: CameraFrames.duration, validFrameDurations: nil)
        ]
        super.init()
    }

    private lazy var pump = FramePump(frames: frames) { [stream] sample, dropped, time in
        stream.send(sample, discontinuity: dropped ? .sampleDropped : [], hostTimeInNanoseconds: time)
    }

    var availableProperties: Set<CMIOExtensionProperty> {
        [.streamActiveFormatIndex, .streamFrameDuration]
    }

    func streamProperties(forProperties keys: Set<CMIOExtensionProperty>) throws
        -> CMIOExtensionStreamProperties
    {
        let values = CMIOExtensionStreamProperties(dictionary: [:])
        if keys.contains(.streamActiveFormatIndex) { values.activeFormatIndex = 0 }
        if keys.contains(.streamFrameDuration) { values.frameDuration = CameraFrames.duration }
        return values
    }

    func setStreamProperties(_ properties: CMIOExtensionStreamProperties) throws {
        if let index = properties.activeFormatIndex, index != 0 {
            throw CameraFrames.Failure("format index", OSStatus(kCMIOHardwareIllegalOperationError))
        }
        if let duration = properties.frameDuration, duration != CameraFrames.duration {
            throw CameraFrames.Failure("frame duration", OSStatus(kCMIOHardwareIllegalOperationError))
        }
    }

    func authorizedToStartStream(for client: CMIOExtensionClient) -> Bool { true }
    func startStream() throws { pump.start() }
    func stopStream() throws { pump.stop() }
}

/// One timer for all readers. Control and delivery share a serial queue so
/// the last stop waits for any in-flight delivery before returning.
final class FramePump {
    typealias Send = (CMSampleBuffer, Bool, UInt64) -> Void
    private let frames: CameraFrames
    private let send: Send
    private let queue = DispatchQueue(label: "com.roomkit.devices.camera.frames", qos: .userInitiated)
    private let log = Logger(subsystem: "com.roomkit.devices.camera", category: "stream")
    private var readers = 0
    private var timer: DispatchSourceTimer?
    private var index: UInt64 = 0
    private var dropped = false

    init(frames: CameraFrames, send: @escaping Send) {
        self.frames = frames
        self.send = send
    }

    func start() {
        queue.sync {
            readers += 1
            guard readers == 1 else { return }
            index = 0
            dropped = false
            let source = DispatchSource.makeTimerSource(queue: queue)
            source.setEventHandler { [weak self] in
                autoreleasepool { self?.tick() }
            }
            source.schedule(
                deadline: .now(), repeating: 1.0 / Double(CameraFrames.fps),
                leeway: .milliseconds(1))
            timer = source
            source.activate()
        }
    }

    func stop() {
        queue.sync {
            guard readers > 0 else { return }
            readers -= 1
            if readers == 0 {
                timer?.cancel()
                timer = nil
            }
        }
    }

    private func tick() {
        let now = CMClockGetTime(CMClockGetHostTimeClock())
        let nanos = CMTimeConvertScale(now, timescale: 1_000_000_000, method: .default)
        defer { index &+= 1 }
        do {
            guard let sample = try frames.sample(at: now, index: index) else {
                dropped = true
                return
            }
            send(sample, dropped, UInt64(nanos.value))
            dropped = false
        } catch {
            if !dropped {
                log.error("Frame delivery failed: \\(String(describing: error), privacy: .public)")
            }
            dropped = true
        }
    }

    deinit { timer?.cancel() }
}
