import CoreMedia
import CoreVideo

/// Look for the moving bar in the same pixel format requested from AVFoundation.
struct PatternMotion {
    private var firstPosition: Int?
    private var firstTime: CMTime?

    mutating func detect(in sample: CMSampleBuffer) -> Bool {
        guard let buffer = CMSampleBufferGetImageBuffer(sample),
            CVPixelBufferGetWidth(buffer) == 1280, CVPixelBufferGetHeight(buffer) == 720,
            CVPixelBufferGetPixelFormatType(buffer) == kCVPixelFormatType_32BGRA,
            CVPixelBufferLockBaseAddress(buffer, .readOnly) == kCVReturnSuccess
        else { return false }
        defer { CVPixelBufferUnlockBaseAddress(buffer, .readOnly) }
        guard let base = CVPixelBufferGetBaseAddress(buffer) else { return false }
        let row = base.advanced(by: CVPixelBufferGetBytesPerRow(buffer) * 100)
        let time = CMSampleBufferGetPresentationTimeStamp(sample)
        // The marker is the only full-white region on this row.
        guard
            let x = (0..<1280).first(where: {
                row.load(fromByteOffset: $0 * 4, as: UInt32.self) == 0xffff_ffff
            })
        else { return false }
        guard time.isNumeric else { return false }
        if let firstPosition, let firstTime {
            return x != firstPosition && time > firstTime
        }
        firstPosition = x
        firstTime = time
        return false
    }
}
