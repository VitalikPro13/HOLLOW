//
//  SampleUploader.swift
//  BroadcastExtension
//
//  VIDEO-ONLY uploader for the rtc_SSFD socket, adapted from the Jitsi Meet /
//  LiveKit broadcast extension SampleUploader (Apache-2.0). Every message is a
//  serialized CFHTTPMessage RESPONSE ("HTTP/1.1 200 OK" + Buffer-Width/Height/
//  Orientation + Content-Length + JPEG body, and now and then Hollow-Stats),
//  the shape the app's HollowBroadcastFrameParser reads.
//
//  Audio deliberately does NOT ride this socket (see AudioSampleUploader).
//
//  Writes start only after the output stream reports .openCompleted, ONE
//  message is in flight at a time, written as hasSpaceAvailable events allow.
//  Frames are paced to 30 fps by presentation time and sent at a long edge of
//  at most 1280 px, which keeps the extension well under its ~50 MB memory
//  ceiling. A frame refused (paced out, or while one is in flight) is kept at
//  output size and sent if nothing newer went out for one interval
//  (FrameGate), since ReplayKit sends nothing once the screen is still.
//

import CoreImage
import CoreMedia
import ReplayKit

class SampleUploader {
    private enum Constants {
        static let chunkLength = 64 * 1024
        static let targetFps = 30.0
        static let maxLongEdge = 1280
        // The app's encoder compresses again; 1.0 made frames several times
        // larger for no visible gain.
        static let jpegQuality: Float = 0.85
        static let statsEverySeconds = 5.0
    }

    // CIContext is costly: one per process.
    private static var imageContext = CIContext(options: [.cacheIntermediates: false])
    private static let sRGB = CGColorSpace(name: CGColorSpace.sRGB)!

    private let connection: BroadcastSocketConnection
    private let serialQueue: DispatchQueue
    private let trailingTimer: DispatchSourceTimer

    // Touched ONLY on serialQueue.
    private var streamOpened = false
    private var dataToSend: Data?
    private var byteIndex = 0

    // Shared by ReplayKit's queue and serialQueue, held only around these
    // fields: ReplayKit's queue never waits on serialQueue, which may sit in a
    // socket write.
    private let stateLock = NSLock()
    private var ready = false
    private var inFlight = false
    private var gate = FrameGate(fps: Constants.targetFps)
    private var held: (buffer: CVPixelBuffer, orientation: UInt)?
    private var trailingSent = 0

    // Touched ONLY on ReplayKit's queue (send is called serially).
    private var stats = BroadcastStats(now: CACurrentMediaTime())
    private var pool: CVPixelBufferPool?
    private var poolSize = (0, 0)

    var paused = false

    init(connection: BroadcastSocketConnection) {
        self.connection = connection
        let queue = DispatchQueue(label: "com.anonlisten.hollow.broadcast.sampleUploader")
        self.serialQueue = queue
        self.trailingTimer = DispatchSource.makeTimerSource(queue: queue)
        trailingTimer.setEventHandler { [weak self] in self?.trailingTimerFired() }
        trailingTimer.schedule(deadline: .distantFuture)
        trailingTimer.resume()
        setupConnection()
    }

    // Called on ReplayKit's queue.
    func send(videoSample sampleBuffer: CMSampleBuffer) {
        if paused { return }
        stats.noteReceived()

        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        let time = pts.isValid ? pts.seconds : CACurrentMediaTime()

        stateLock.lock()
        let busy = inFlight || !ready
        let verdict = gate.offer(time: time, busy: busy)
        if verdict == .send {
            held = nil
            inFlight = true
        }
        let trailing = trailingSent
        trailingSent = 0
        stateLock.unlock()
        stats.noteTrailing(trailing)

        let orientation = SampleUploader.orientation(of: sampleBuffer)
        guard let scaled = scaledCopy(of: sampleBuffer) else {
            stats.noteFailed()
            if verdict == .send { finishInFlight() }
            return
        }

        if verdict == .hold {
            if busy { stats.noteBusy() } else { stats.notePaced() }
            stateLock.lock()
            held = (scaled, orientation)
            stateLock.unlock()
            armTrailingTimer()
            return
        }

        let started = CACurrentMediaTime()
        let header = stats.takeSummary(now: started, every: Constants.statsEverySeconds,
                                       memoryMB: SampleUploader.footprintMB)
        if let header = header {
            NSLog("[HollowBroadcast] \(header)")
        }
        guard let message = message(from: scaled, orientation: orientation, stats: header) else {
            stats.noteFailed()
            finishInFlight()
            return
        }
        stats.noteSent(prepareSeconds: CACurrentMediaTime() - started, bytes: message.count)
        serialQueue.async { [weak self] in
            self?.startSending(message)
        }
    }

    // MARK: Private

    private func armTrailingTimer() {
        trailingTimer.schedule(deadline: .now() + 1.0 / Constants.targetFps)
    }

    private func finishInFlight() {
        stateLock.lock()
        inFlight = false
        stateLock.unlock()
    }

    // serialQueue: one interval after the newest held frame.
    private func trailingTimerFired() {
        stateLock.lock()
        let due = gate.trailingDue(busy: inFlight || !ready)
        let frame = due ? held : nil
        if due { held = nil }
        if frame != nil { inFlight = true }
        let stillHolding = gate.holding
        stateLock.unlock()

        guard let frame = frame else {
            if stillHolding { armTrailingTimer() }
            return
        }
        guard let message = message(from: frame.buffer, orientation: frame.orientation,
                                     stats: nil) else {
            finishInFlight()
            return
        }
        stateLock.lock()
        trailingSent += 1
        stateLock.unlock()
        startSending(message)
    }

    private func setupConnection() {
        connection.didOpen = { [weak self] in
            self?.serialQueue.async {
                guard let self = self else { return }
                self.streamOpened = true
                self.stateLock.lock()
                self.ready = true
                self.stateLock.unlock()
                self.sendDataChunk()
            }
        }
        connection.streamHasSpaceAvailable = { [weak self] in
            self?.serialQueue.async {
                self?.sendDataChunk()
            }
        }
    }

    // serialQueue.
    private func startSending(_ message: Data) {
        dataToSend = message
        byteIndex = 0
        sendDataChunk()
    }

    /// Write one chunk of the in-flight message (serialQueue); the next chunk
    /// rides the next hasSpaceAvailable event.
    private func sendDataChunk() {
        guard streamOpened, let data = dataToSend else { return }

        let bytesLeft = data.count - byteIndex
        let length = min(bytesLeft, Constants.chunkLength)
        let written = data[byteIndex..<(byteIndex + length)].withUnsafeBytes {
            guard let ptr = $0.bindMemory(to: UInt8.self).baseAddress else { return 0 }
            return connection.writeToStream(buffer: ptr, maxLength: length)
        }

        if written > 0 {
            byteIndex += written
            if byteIndex >= data.count {
                dataToSend = nil
                byteIndex = 0
                finishInFlight()
            }
        } else {
            NSLog("[HollowBroadcast] video writeToStream failure")
        }
    }

    private static func orientation(of buffer: CMSampleBuffer) -> UInt {
        let attachment = CMGetAttachment(
            buffer, key: RPVideoSampleOrientationKey as CFString,
            attachmentModeOut: nil) as? NSNumber
        return attachment?.uintValue ?? 0
    }

    /// The sample scaled to output size in a buffer of our own pool, so a held
    /// frame never keeps one of ReplayKit's pooled buffers (ReplayKit's queue).
    private func scaledCopy(of sample: CMSampleBuffer) -> CVPixelBuffer? {
        guard let imageBuffer = CMSampleBufferGetImageBuffer(sample) else { return nil }
        let inWidth = CVPixelBufferGetWidth(imageBuffer)
        let inHeight = CVPixelBufferGetHeight(imageBuffer)
        let (width, height) = BroadcastFrameMath.outputSize(
            width: inWidth, height: inHeight, maxLongEdge: Constants.maxLongEdge)
        guard width > 0, height > 0 else { return nil }
        stats.inputSize = (inWidth, inHeight)
        stats.outputSize = (width, height)

        if pool == nil || poolSize != (width, height) {
            pool = nil
            let attributes: [String: Any] = [
                kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA,
                kCVPixelBufferWidthKey as String: width,
                kCVPixelBufferHeightKey as String: height,
                kCVPixelBufferIOSurfacePropertiesKey as String: [String: Any](),
            ]
            var created: CVPixelBufferPool?
            CVPixelBufferPoolCreate(kCFAllocatorDefault, nil, attributes as CFDictionary, &created)
            pool = created
            poolSize = (width, height)
        }
        guard let pool = pool else { return nil }
        var output: CVPixelBuffer?
        guard CVPixelBufferPoolCreatePixelBuffer(kCFAllocatorDefault, pool, &output) == kCVReturnSuccess,
              let target = output else { return nil }

        let source = CIImage(cvPixelBuffer: imageBuffer)
        let inW = source.extent.width, inH = source.extent.height
        guard inW > 0, inH > 0 else { return nil }
        var image = source
        if CGFloat(width) != inW || CGFloat(height) != inH {
            // Lanczos keeps small text readable where a plain affine scale
            // aliases it.
            let scale = CGFloat(height) / inH
            guard let filter = CIFilter(name: "CILanczosScaleTransform") else { return nil }
            filter.setValue(source, forKey: kCIInputImageKey)
            filter.setValue(scale, forKey: kCIInputScaleKey)
            filter.setValue((CGFloat(width) / inW) / scale, forKey: kCIInputAspectRatioKey)
            guard let scaled = filter.outputImage else { return nil }
            image = scaled
        }
        SampleUploader.imageContext.render(
            image, to: target, bounds: CGRect(x: 0, y: 0, width: width, height: height),
            colorSpace: SampleUploader.sRGB)
        return target
    }

    private func message(from buffer: CVPixelBuffer, orientation: UInt,
                         stats header: String?) -> Data? {
        let width = CVPixelBufferGetWidth(buffer)
        let height = CVPixelBufferGetHeight(buffer)
        let options: [CIImageRepresentationOption: Float] =
            [kCGImageDestinationLossyCompressionQuality
                as CIImageRepresentationOption: Constants.jpegQuality]
        guard let jpeg = SampleUploader.imageContext.jpegRepresentation(
            of: CIImage(cvPixelBuffer: buffer), colorSpace: SampleUploader.sRGB, options: options)
        else {
            NSLog("[HollowBroadcast] corrupted image buffer")
            return nil
        }

        let httpResponse = CFHTTPMessageCreateResponse(
            kCFAllocatorDefault, 200, nil, kCFHTTPVersion1_1).takeRetainedValue()
        CFHTTPMessageSetHeaderFieldValue(
            httpResponse, "Content-Length" as CFString, String(jpeg.count) as CFString)
        CFHTTPMessageSetHeaderFieldValue(
            httpResponse, "Buffer-Width" as CFString, String(width) as CFString)
        CFHTTPMessageSetHeaderFieldValue(
            httpResponse, "Buffer-Height" as CFString, String(height) as CFString)
        CFHTTPMessageSetHeaderFieldValue(
            httpResponse, "Buffer-Orientation" as CFString, String(orientation) as CFString)
        if let header = header {
            CFHTTPMessageSetHeaderFieldValue(
                httpResponse, "Hollow-Stats" as CFString, header as CFString)
        }
        CFHTTPMessageSetBody(httpResponse, jpeg as CFData)

        return CFHTTPMessageCopySerializedMessage(httpResponse)?
            .takeRetainedValue() as Data?
    }

    /// The extension's memory footprint, the figure iOS holds to its limit.
    private static func footprintMB() -> Int {
        var info = task_vm_info_data_t()
        var count = mach_msg_type_number_t(
            MemoryLayout<task_vm_info_data_t>.size / MemoryLayout<natural_t>.size)
        let result = withUnsafeMutablePointer(to: &info) {
            $0.withMemoryRebound(to: integer_t.self, capacity: Int(count)) {
                task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), $0, &count)
            }
        }
        return result == KERN_SUCCESS ? Int(info.phys_footprint / (1024 * 1024)) : -1
    }
}
