import CoreMediaIO
import Foundation
import ImageIO

/// Run the actual provider and its frame producer in-process. No system registration.
@main
struct CameraTests {
    static func main() throws {
        try provider()
        try pattern()
        try incoming()
        try verifyMotion()
        try backPressure()
        try lifecycle()
        print("RoomKit Camera self-test passed")
    }

    static func provider() throws {
        let source = try CameraProvider(frames: CameraFrames())
        let device = source.camera.device
        let output = source.camera.output
        precondition(source.provider.devices == [device])
        precondition(device.localizedName == "RoomKit Camera")
        precondition(device.deviceID == CameraDevice.id)
        let input = source.camera.input
        precondition(
            device.streams.count == 2 && device.streams.contains(output.stream)
                && device.streams.contains(input.stream))
        precondition(input.stream.direction == .sink && input.stream.streamID == CameraInput.id)
        let sink = try input.streamProperties(forProperties: input.availableProperties)
        precondition(sink.sinkBufferQueueSize == 3 && sink.sinkBuffersRequiredForStartup == 1)
        precondition(output.stream.streamID == CameraOutput.id)
        precondition(output.stream.direction == .source)
        precondition(output.formats.count == 1)
        let props = try output.streamProperties(forProperties: output.availableProperties)
        precondition(props.activeFormatIndex == 0 && props.frameDuration == CameraFrames.duration)
        try output.setStreamProperties(props)
        props.activeFormatIndex = 1
        do {
            try output.setStreamProperties(props)
            preconditionFailure("Unexpected format accepted")
        } catch is CameraFrames.Failure {}
        print("Provider and stream properties OK")
    }

    static func incoming() throws {
        let frames = try CameraFrames()
        let image = try frames.sample(at: .zero, index: 0)!
        let source = CMSampleBufferGetImageBuffer(image)!
        func firstPixel(_ time: CMTime) throws -> UInt32 {
            let sample = try frames.sample(at: time, index: 1)!
            precondition(CMSampleBufferGetPresentationTimeStamp(sample) == time)
            let buffer = CMSampleBufferGetImageBuffer(sample)!
            precondition(buffer !== source)
            CVPixelBufferLockBaseAddress(buffer, .readOnly)
            defer { CVPixelBufferUnlockBaseAddress(buffer, .readOnly) }
            return CVPixelBufferGetBaseAddress(buffer)!.load(as: UInt32.self)
        }
        frames.receive(source, at: .zero)
        let live = try firstPixel(CameraFrames.duration)
        let expired = try firstPixel(CMTime(value: 1, timescale: 1))
        frames.receive(source, at: .zero)
        frames.clear()
        let cleared = try firstPixel(.zero)
        precondition(live == 0xffff_ffff && expired == 0xffeb_ebeb && cleared == expired)
        print("Injected image, retiming and fallback OK")
    }

    static func pattern() throws {
        let frames = try CameraFrames()
        let time = CMTime(value: 123, timescale: 30)
        for index: UInt64 in [0, 1, 159, 160] {
            guard let sample = try frames.sample(at: time, index: index),
                let buffer = CMSampleBufferGetImageBuffer(sample)
            else {
                preconditionFailure("No image")
            }
            precondition(CMSampleBufferGetPresentationTimeStamp(sample) == time)
            precondition(CMSampleBufferGetDuration(sample) == CMTime(value: 1, timescale: 30))
            precondition(CVPixelBufferGetWidth(buffer) == 1280 && CVPixelBufferGetHeight(buffer) == 720)
            precondition(CVPixelBufferGetPixelFormatType(buffer) == kCVPixelFormatType_32BGRA)
            precondition(CVPixelBufferGetIOSurface(buffer) != nil)
            precondition(CVPixelBufferLockBaseAddress(buffer, .readOnly) == kCVReturnSuccess)
            defer { CVPixelBufferUnlockBaseAddress(buffer, .readOnly) }
            let base = CVPixelBufferGetBaseAddress(buffer)!
            let stride = CVPixelBufferGetBytesPerRow(buffer)
            func pixel(_ x: Int, _ y: Int) -> UInt32 {
                base.load(fromByteOffset: y * stride + x * 4, as: UInt32.self)
            }
            let marker = Int(index % 160) * 8
            precondition(pixel(marker, 250) == 0xffff_ffff)
            precondition(pixel(marker + 7, 250) == 0xffff_ffff)
            precondition(pixel(170, 100) == 0xffeb_eb10)
            precondition(pixel(850, 400) == 0xffeb_1010)
            precondition(pixel(0, 719) == 0xff10_1826)
            if index == 1 {
                precondition(pixel(0, 100) == 0xffeb_ebeb)
                if let path = CommandLine.arguments.dropFirst().first {
                    let context = CGContext(
                        data: base, width: 1280, height: 720, bitsPerComponent: 8, bytesPerRow: stride,
                        space: CGColorSpaceCreateDeviceRGB(),
                        bitmapInfo: CGBitmapInfo.byteOrder32Little.rawValue
                            | CGImageAlphaInfo.premultipliedFirst.rawValue)!
                    let dest = CGImageDestinationCreateWithURL(
                        URL(fileURLWithPath: path) as CFURL, "public.png" as CFString, 1, nil)!
                    CGImageDestinationAddImage(dest, context.makeImage()!, nil)
                    precondition(CGImageDestinationFinalize(dest))
                }
            }
        }
        print("IOSurface, timing, color bars and moving marker OK")
    }

    static func verifyMotion() throws {
        let frames = try CameraFrames()
        var pattern = PatternMotion()
        let initial = try frames.sample(at: .zero, index: 0)!
        let still = try frames.sample(at: CameraFrames.duration, index: 0)!
        let stale = try frames.sample(at: .zero, index: 1)!
        let moved = try frames.sample(at: CameraFrames.duration, index: 1)!
        precondition(!pattern.detect(in: initial))
        precondition(!pattern.detect(in: still))
        precondition(!pattern.detect(in: stale))
        precondition(pattern.detect(in: moved))
        print("Moving pattern detection OK")
    }

    static func backPressure() throws {
        let frames = try CameraFrames()
        var held: [CMSampleBuffer] = []
        for i in 0..<CameraFrames.poolLimit {
            let frame = try frames.sample(at: .zero, index: UInt64(i))
            held.append(frame!)
        }
        let unavailable = try frames.sample(at: .zero, index: 7)
        precondition(unavailable == nil)
        held.removeAll()
        let recovered = try frames.sample(at: .zero, index: 8)
        precondition(recovered != nil)
        print("Bounded pool and recovery OK")
    }

    static func lifecycle() throws {
        let ready = DispatchSemaphore(value: 0)
        var last: UInt64 = 0
        var count = 0
        let pump = FramePump(frames: try CameraFrames()) { sample, dropped, nanos in
            precondition(!dropped && nanos > last)
            let pts = CMTimeConvertScale(
                CMSampleBufferGetPresentationTimeStamp(sample),
                timescale: 1_000_000_000, method: .default)
            precondition(UInt64(pts.value) == nanos)
            last = nanos
            count += 1
            ready.signal()
        }
        func checkFrames(_ n: Int) {
            for _ in 0..<n { precondition(ready.wait(timeout: .now() + 2) == .success) }
        }
        pump.start()
        pump.start()
        checkFrames(5)
        pump.stop()
        checkFrames(5)
        pump.stop()
        pump.stop()
        let stopped = count
        Thread.sleep(forTimeInterval: 0.12)
        precondition(count == stopped)
        pump.start()
        checkFrames(3)
        pump.stop()
        precondition(count > stopped)
        print("Multiple readers, stop and restart OK")
    }
}
