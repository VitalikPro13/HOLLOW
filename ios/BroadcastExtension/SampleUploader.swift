//
//  SampleUploader.swift
//  BroadcastExtension
//
//  VIDEO-ONLY uploader for the rtc_SSFD socket, adapted from the Jitsi Meet /
//  LiveKit broadcast extension SampleUploader (Apache-2.0). Every message is a
//  serialized CFHTTPMessage RESPONSE ("HTTP/1.1 200 OK" + Buffer-Width/Height/
//  Orientation + Content-Length + JPEG body, plus Hollow-Capture-Us and now
//  and then Hollow-Stats), the shape the app's HollowBroadcastFrameParser reads.
//
//  Audio deliberately does NOT ride this socket (see AudioSampleUploader).
//
//  Three queues, none waiting on another: ReplayKit's delivery queue only
//  decides (FrameGate, by presentation time, 30 fps) and hands the sample on;
//  prepareQueue scales (long edge at most 1280) and JPEG-encodes one frame at
//  a time; writeQueue writes only while the socket has space (a write into a
//  full socket waits for the app), one message in flight and one waiting
//  (WriterSlot), so preparing the next frame overlaps writing the last; with
//  one waiting, the gate counts as busy, so a stalled app holds at most two
//  messages and one frame here, never a growing queue. ReplayKit may deliver app audio on the same
//  queue as video, so the video work never runs there. A refused frame is
//  kept and sent if nothing newer went out for one interval, since ReplayKit
//  sends nothing once the screen is still.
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
    }

    /// A sample waiting to be prepared. It keeps one of ReplayKit's buffers:
    /// at most two at a time (one preparing, one held), each replaced by the
    /// next sample or sent within about an interval.
    private struct Pending {
        let buffer: CVPixelBuffer
        let orientation: UInt
        let captureNs: Int64
    }

    // CIContext is costly: one per process.
    private static var imageContext = CIContext(options: [.cacheIntermediates: false])
    private static let sRGB = CGColorSpace(name: CGColorSpace.sRGB)!

    private let connection: BroadcastSocketConnection
    private let monitor: BroadcastMonitor
    private let log: BroadcastLog
    private let prepareQueue = DispatchQueue(
        label: "com.anonlisten.hollow.broadcast.prepare", qos: .userInitiated)
    private let writeQueue = DispatchQueue(
        label: "com.anonlisten.hollow.broadcast.write", qos: .userInitiated)
    private let trailingTimer: DispatchSourceTimer

    // Touched ONLY on writeQueue.
    private var streamOpened = false
    private var writer = WriterSlot<Data>()
    private var byteIndex = 0
    private var writeFailures = 0

    // Shared by ReplayKit's queue, prepareQueue and writeQueue, held only
    // around these fields.
    private let stateLock = NSLock()
    private var ready = false
    private var preparing = false
    // Messages prepared and not yet written whole (or superseded).
    private var queuedMessages = 0
    private var gate = FrameGate(fps: Constants.targetFps)
    private var held: Pending?

    // Touched ONLY on prepareQueue.
    private var pool: CVPixelBufferPool?
    private var poolSize = (0, 0)

    // ReplayKit's queue only.
    private var loggedQueue = false

    var paused = false

    init(connection: BroadcastSocketConnection, monitor: BroadcastMonitor, log: BroadcastLog) {
        self.connection = connection
        self.monitor = monitor
        self.log = log
        trailingTimer = DispatchSource.makeTimerSource(queue: prepareQueue)
        trailingTimer.setEventHandler { [weak self] in self?.trailingTimerFired() }
        trailingTimer.schedule(deadline: .distantFuture)
        trailingTimer.resume()
        setupConnection()
    }

    // Called on ReplayKit's queue: decide and hand over, nothing slower.
    func send(videoSample sampleBuffer: CMSampleBuffer) {
        if paused { return }
        let received = CACurrentMediaTime()
        if !loggedQueue {
            loggedQueue = true
            log.write("first video sample on \(BroadcastQueues.current())")
        }
        guard let buffer = CMSampleBufferGetImageBuffer(sampleBuffer) else {
            monitor.update { $0.videoIn += 1; $0.failed += 1 }
            return
        }
        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        let pacingTime = pts.isValid ? pts.seconds : received
        let frame = Pending(
            buffer: buffer,
            orientation: SampleUploader.orientation(of: sampleBuffer),
            captureNs: BroadcastFrameMath.captureNs(
                ptsNs: pts.isValid ? Int64(pts.seconds * 1e9) : nil,
                receivedNs: Int64(received * 1e9)))

        stateLock.lock()
        let busy = busyLocked
        let verdict = gate.offer(time: pacingTime, busy: busy)
        if verdict == .send {
            held = nil
            preparing = true
        } else {
            held = frame
        }
        stateLock.unlock()

        if verdict == .send {
            prepareQueue.async { [weak self] in self?.prepare(frame) }
        } else {
            armTrailingTimer()
        }
        let spent = CACurrentMediaTime() - received
        monitor.update {
            $0.videoIn += 1
            $0.callback.note(spent)
            if verdict == .hold {
                if busy { $0.busy += 1 } else { $0.paced += 1 }
            }
        }
    }

    // MARK: Private

    /// Under stateLock.
    private var busyLocked: Bool {
        BroadcastFrameMath.busy(preparing: preparing, ready: ready, queuedMessages: queuedMessages)
    }

    private func messageDone() {
        stateLock.lock()
        queuedMessages -= 1
        stateLock.unlock()
    }

    private func armTrailingTimer() {
        trailingTimer.schedule(deadline: .now() + 1.0 / Constants.targetFps)
    }

    // prepareQueue: one interval after the newest held frame.
    private func trailingTimerFired() {
        stateLock.lock()
        let due = gate.trailingDue(busy: busyLocked)
        let frame = due ? held : nil
        if due { held = nil }
        if frame != nil { preparing = true }
        let stillHolding = gate.holding
        stateLock.unlock()

        guard let frame = frame else {
            if stillHolding { armTrailingTimer() }
            return
        }
        monitor.update { $0.trailing += 1 }
        prepare(frame)
    }

    // prepareQueue: scale, JPEG, hand to the writer.
    private func prepare(_ frame: Pending) {
        let started = CACurrentMediaTime()
        monitor.prepareStarted(at: started)
        let message = scaledCopy(of: frame.buffer).flatMap {
            message(from: $0, orientation: frame.orientation, captureNs: frame.captureNs,
                    stats: monitor.takeHeader())
        }
        stateLock.lock()
        preparing = false
        if message != nil { queuedMessages += 1 }
        stateLock.unlock()
        monitor.prepareFinished()

        let spent = CACurrentMediaTime() - started
        guard let message = message else {
            monitor.update { $0.failed += 1 }
            return
        }
        monitor.update {
            $0.sent += 1
            $0.bytes += message.count
            $0.prepare.note(spent)
            $0.sendGaps.note(Double(frame.captureNs) / 1e9)
        }
        writeQueue.async { [weak self] in self?.submit(message) }
    }

    private func setupConnection() {
        connection.didOpen = { [weak self] in
            self?.writeQueue.async {
                guard let self = self else { return }
                self.streamOpened = true
                self.stateLock.lock()
                self.ready = true
                self.stateLock.unlock()
                self.pump()
            }
        }
        connection.streamHasSpaceAvailable = { [weak self] in
            self?.writeQueue.async {
                self?.pump()
            }
        }
    }

    // writeQueue.
    private func submit(_ message: Data) {
        let (start, superseded) = writer.submit(message)
        if superseded {
            messageDone()
            monitor.update { $0.superseded += 1 }
        }
        if start != nil {
            byteIndex = 0
            monitor.writeStarted(at: CACurrentMediaTime())
            pump()
        }
    }

    /// Writes chunks of the current message while the socket has space
    /// (writeQueue); the rest rides the next hasSpaceAvailable event.
    private func pump() {
        while streamOpened, let data = writer.current, connection.hasSpaceAvailable {
            let length = min(data.count - byteIndex, Constants.chunkLength)
            let written = data[byteIndex..<(byteIndex + length)].withUnsafeBytes {
                guard let ptr = $0.bindMemory(to: UInt8.self).baseAddress else { return 0 }
                return connection.writeToStream(buffer: ptr, maxLength: length)
            }
            guard written > 0 else {
                writeFailures += 1
                if writeFailures <= 3 || writeFailures % 100 == 0 {
                    log.write("video write failed (\(written), \(writeFailures) so far)")
                }
                return
            }
            byteIndex += written
            if byteIndex >= data.count {
                byteIndex = 0
                monitor.writeFinished(at: CACurrentMediaTime())
                messageDone()
                if writer.finish() != nil {
                    monitor.writeStarted(at: CACurrentMediaTime())
                }
            }
        }
    }

    private static func orientation(of buffer: CMSampleBuffer) -> UInt {
        let attachment = CMGetAttachment(
            buffer, key: RPVideoSampleOrientationKey as CFString,
            attachmentModeOut: nil) as? NSNumber
        return attachment?.uintValue ?? 0
    }

    /// The frame scaled to output size in a buffer of our own pool
    /// (prepareQueue).
    private func scaledCopy(of imageBuffer: CVPixelBuffer) -> CVPixelBuffer? {
        let inWidth = CVPixelBufferGetWidth(imageBuffer)
        let inHeight = CVPixelBufferGetHeight(imageBuffer)
        let (width, height) = BroadcastFrameMath.outputSize(
            width: inWidth, height: inHeight, maxLongEdge: Constants.maxLongEdge)
        guard width > 0, height > 0 else { return nil }
        monitor.update {
            $0.inputSize = (inWidth, inHeight)
            $0.outputSize = (width, height)
        }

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

    private func message(from buffer: CVPixelBuffer, orientation: UInt, captureNs: Int64,
                         stats header: String?) -> Data? {
        let width = CVPixelBufferGetWidth(buffer)
        let height = CVPixelBufferGetHeight(buffer)
        let options: [CIImageRepresentationOption: Float] =
            [kCGImageDestinationLossyCompressionQuality
                as CIImageRepresentationOption: Constants.jpegQuality]
        guard let jpeg = SampleUploader.imageContext.jpegRepresentation(
            of: CIImage(cvPixelBuffer: buffer), colorSpace: SampleUploader.sRGB, options: options)
        else {
            log.write("JPEG encode failed")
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
        CFHTTPMessageSetHeaderFieldValue(
            httpResponse, "Hollow-Capture-Us" as CFString, String(captureNs / 1000) as CFString)
        if let header = header {
            CFHTTPMessageSetHeaderFieldValue(
                httpResponse, "Hollow-Stats" as CFString, header as CFString)
        }
        CFHTTPMessageSetBody(httpResponse, jpeg as CFData)

        return CFHTTPMessageCopySerializedMessage(httpResponse)?
            .takeRetainedValue() as Data?
    }
}

/// Names the queue and thread a callback runs on, for the log: whether
/// ReplayKit delivers video and app audio on one queue decides whether slow
/// video work can starve the share's audio.
enum BroadcastQueues {
    static func current() -> String {
        let label = String(cString: __dispatch_queue_get_label(nil))
        return "queue \(label) thread \(pthread_mach_thread_np(pthread_self()))"
    }
}
