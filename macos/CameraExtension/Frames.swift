import CoreGraphics
import CoreMedia
import CoreText
import CoreVideo
import Foundation

/// Single format advertised by the first camera. All timestamps use the host clock.
final class CameraFrames {
    static let width = 1280
    static let height = 720
    static let fps: Int32 = 30
    static let duration = CMTime(value: 1, timescale: fps)
    static let poolLimit = 6

    let format: CMVideoFormatDescription
    private let pool: CVPixelBufferPool
    private let allocation: CFDictionary =
        [
            kCVPixelBufferPoolAllocationThresholdKey: CameraFrames.poolLimit
        ] as CFDictionary
    private let card: [UInt32]

    // Hold at most one writer image. Never send the writer's timestamps,
    // attachments or backing memory directly to camera clients.
    private let lock = NSLock()
    private var latest: (CVPixelBuffer, CMTime)?

    func receive(_ buffer: CVPixelBuffer, at time: CMTime) {
        guard CVPixelBufferGetWidth(buffer) == Self.width,
            CVPixelBufferGetHeight(buffer) == Self.height,
            CVPixelBufferGetPixelFormatType(buffer) == kCVPixelFormatType_32BGRA,
            CVPixelBufferGetBytesPerRow(buffer) >= Self.width * 4
        else { return }
        lock.lock()
        latest = (buffer, time)
        lock.unlock()
    }

    func clear() {
        lock.lock()
        latest = nil
        lock.unlock()
    }

    private func current(at time: CMTime) -> CVPixelBuffer? {
        lock.lock()
        defer { lock.unlock() }
        if let (_, stamp) = latest, time - stamp >= CMTime(value: 1, timescale: 1) {
            latest = nil
        }
        return latest?.0
    }

    struct Failure: Error {
        let operation: String
        let status: OSStatus

        init(_ operation: String, _ status: OSStatus) {
            self.operation = operation
            self.status = status
        }
    }

    init() throws {
        var description: CMVideoFormatDescription?
        let status = CMVideoFormatDescriptionCreate(
            allocator: nil, codecType: kCVPixelFormatType_32BGRA,
            width: Int32(Self.width), height: Int32(Self.height),
            extensions: nil, formatDescriptionOut: &description)
        guard status == noErr, let description else { throw Failure("video format", status) }
        format = description

        // IOSurface-backed buffers travel across the extension boundary without
        // exposing memory owned by the producer.
        let attributes: [CFString: Any] = [
            kCVPixelBufferWidthKey: Self.width,
            kCVPixelBufferHeightKey: Self.height,
            kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_32BGRA,
            kCVPixelBufferIOSurfacePropertiesKey: [:] as NSDictionary,
        ]
        var newPool: CVPixelBufferPool?
        let result = CVPixelBufferPoolCreate(nil, nil, attributes as CFDictionary, &newPool)
        guard result == kCVReturnSuccess, let newPool else { throw Failure("buffer pool", result) }
        pool = newPool
        card = Self.makeCard()
    }

    /// Render static content just once. Little-endian 0xAARRGGBB words are BGRA in memory.
    private static func makeCard() -> [UInt32] {
        let colors: [UInt32] = [
            0xffeb_ebeb, 0xffeb_eb10, 0xff10_ebeb, 0xff10_eb10,
            0xffeb_10eb, 0xffeb_1010, 0xff10_10eb, 0xff10_1010,
        ]
        var pixels = [UInt32](repeating: 0xff10_1826, count: width * height)
        for y in 0..<(height - 132) {
            for x in 0..<width {
                pixels[y * width + x] = colors[x * colors.count / width]
            }
        }
        pixels.withUnsafeMutableBytes { bytes in
            let flags =
                CGBitmapInfo.byteOrder32Little.rawValue | CGImageAlphaInfo.premultipliedFirst.rawValue
            guard
                let context = CGContext(
                    data: bytes.baseAddress, width: width, height: height, bitsPerComponent: 8,
                    bytesPerRow: width * 4, space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: flags
                )
            else { return }
            func label(_ text: String, _ font: String, _ size: CGFloat, _ x: CGFloat) {
                let attrs: [NSAttributedString.Key: Any] = [
                    NSAttributedString.Key(kCTFontAttributeName as String):
                        CTFontCreateWithName(font as CFString, size, nil),
                    NSAttributedString.Key(kCTForegroundColorAttributeName as String):
                        CGColor(gray: 1, alpha: 1),
                ]
                let line = CTLineCreateWithAttributedString(
                    NSAttributedString(string: text, attributes: attrs))
                context.textPosition = CGPoint(x: x, y: 51)
                CTLineDraw(line, context)
            }
            label("RoomKit Camera", "HelveticaNeue-Bold", 42, 48)
            label("1280 × 720    /    30 fps", "Menlo", 24, 872)
        }
        return pixels
    }

    /// A slow reader may hold every buffer. Drop the current frame in that case.
    func sample(at time: CMTime, index: UInt64) throws -> CMSampleBuffer? {
        var buffer: CVPixelBuffer?
        let status = CVPixelBufferPoolCreatePixelBufferWithAuxAttributes(nil, pool, allocation, &buffer)
        if status == kCVReturnWouldExceedAllocationThreshold { return nil }
        guard status == kCVReturnSuccess, let buffer else { throw Failure("pixel buffer", status) }
        try draw(buffer, index: index, input: current(at: time))

        var timing = CMSampleTimingInfo(
            duration: Self.duration, presentationTimeStamp: time, decodeTimeStamp: .invalid)
        var sample: CMSampleBuffer?
        let result = CMSampleBufferCreateReadyWithImageBuffer(
            allocator: nil, imageBuffer: buffer, formatDescription: format,
            sampleTiming: &timing, sampleBufferOut: &sample)
        guard result == noErr, let sample else { throw Failure("video sample", result) }
        return sample
    }

    private func draw(_ buffer: CVPixelBuffer, index: UInt64, input: CVPixelBuffer?) throws {
        let status = CVPixelBufferLockBaseAddress(buffer, [])
        guard status == kCVReturnSuccess else { throw Failure("lock", status) }
        defer { CVPixelBufferUnlockBaseAddress(buffer, []) }
        let stride = CVPixelBufferGetBytesPerRow(buffer)
        let rowSize = Self.width * 4
        guard let base = CVPixelBufferGetBaseAddress(buffer), stride >= rowSize else {
            throw Failure("buffer layout", kCVReturnInvalidArgument)
        }
        if let input, CVPixelBufferLockBaseAddress(input, .readOnly) == kCVReturnSuccess {
            defer { CVPixelBufferUnlockBaseAddress(input, .readOnly) }
            if let source = CVPixelBufferGetBaseAddress(input) {
                let inputStride = CVPixelBufferGetBytesPerRow(input)
                for row in 0..<Self.height {
                    base.advanced(by: row * stride).copyMemory(
                        from: source.advanced(by: row * inputStride), byteCount: rowSize)
                }
                return
            }
        }
        // Eight pixels per frame, wrapping at the right edge.
        let x = Int(index % UInt64(Self.width / 8)) * 8
        card.withUnsafeBytes { pixels in
            guard let src = pixels.baseAddress else { return }
            for row in 0..<Self.height {
                let dest = base.advanced(by: row * stride)
                dest.copyMemory(from: src.advanced(by: row * rowSize), byteCount: rowSize)
                if row < Self.height - 132 {
                    memset(dest.advanced(by: x * 4), 255, 8 * 4)
                }
            }
        }
    }
}
