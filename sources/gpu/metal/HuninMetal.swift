import Foundation
import Metal
import QuartzCore

enum CaptureError: Error {
    case unavailable(String)
    case failed(String)
}

// One instrument per queue. The application owns encoding and dispatch count.
// The caller supplies a unique operation ID per invocation.
struct HuninMetal {
    let queue: MTLCommandQueue
    let counters: [MTLCounterSet]
    let setName: String
    let sample: MTLCounterSampleBuffer?
    let stream: FileHandle?

    init(queue: MTLCommandQueue) throws {
        self.queue = queue
        let env = ProcessInfo.processInfo.environment
        let device = queue.device
        counters = device.counterSets ?? []
        let name = env["HUNIN_METAL_SET"] ?? MTLCommonCounterSet.timestamp.rawValue
        setName = name
        guard let path = env["HUNIN_STREAM"] else {
            stream = nil
            sample = nil
            return
        }
        stream = try FileHandle(forWritingTo: URL(fileURLWithPath: path))
        guard device.supportsCounterSampling(.atStageBoundary),
              let set = counters.first(where: { $0.name == name })
        else { throw CaptureError.unavailable("stage sampling or counter set \(setName)") }
        let desc = MTLCounterSampleBufferDescriptor()
        desc.counterSet = set
        desc.sampleCount = 4
        desc.storageMode = .shared
        sample = try device.makeCounterSampleBuffer(descriptor: desc)
        guard let readyPath = env["HUNIN_READY"], let gatePath = env["HUNIN_GO"],
              let limit = Double(env["HUNIN_PREPARATION_MS"] ?? ""), limit > 0, limit <= 86400000,
              !FileManager.default.fileExists(atPath: gatePath),
              !FileManager.default.fileExists(atPath: readyPath)
        else { throw CaptureError.failed("invalid or stale launch") }
        let ready = URL(fileURLWithPath: readyPath)
        let gate = URL(fileURLWithPath: gatePath)
        let deadline = CACurrentMediaTime() + limit / 1000
        try device.name.write(to: ready, atomically: true, encoding: .utf8)
        while true {
            guard CACurrentMediaTime() < deadline, getppid() != 1,
                  FileManager.default.fileExists(atPath: ready.path) else {
                throw CaptureError.failed("owner gone or preparation expired")
            }
            if (try? String(contentsOf: gate, encoding: .utf8)) == "release" { break }
            Thread.sleep(forTimeInterval: 0.001)
        }
    }

    func compute(_ pipeline: MTLComputePipelineState, operation: String,
                 encode: (MTLComputeCommandEncoder) -> Void) throws {
        let pass = MTLComputePassDescriptor()
        if let buffer = sample {
            let attachment = pass.sampleBufferAttachments[0]!
            attachment.sampleBuffer = buffer
            attachment.startOfEncoderSampleIndex = 0
            attachment.endOfEncoderSampleIndex = 1
        }
        guard let command = queue.makeCommandBuffer(),
              let encoder = command.makeComputeCommandEncoder(descriptor: pass)
        else { throw CaptureError.failed("encoder creation") }
        command.label = operation
        encoder.setComputePipelineState(pipeline)
        encode(encoder)
        encoder.endEncoding()
        try submit(command, operation: operation, type: "compute", details: [
            "pipeline": pipeline.label ?? "", "thread_execution_width": pipeline.threadExecutionWidth,
            "max_threads": pipeline.maxTotalThreadsPerThreadgroup,
            "static_threadgroup_bytes": pipeline.staticThreadgroupMemoryLength,
        ])
    }

    func render(_ pipeline: MTLRenderPipelineState, pass: MTLRenderPassDescriptor, operation: String,
                encode: (MTLRenderCommandEncoder) -> Void) throws {
        // Keep the caller's descriptor untouched, including its existing counters.
        guard let copy = pass.copy() as? MTLRenderPassDescriptor else {
            throw CaptureError.failed("cannot copy render pass")
        }
        if let buffer = sample {
            let attachment = copy.sampleBufferAttachments[0]!
            guard attachment.sampleBuffer == nil else { throw CaptureError.failed("counter conflict") }
            attachment.sampleBuffer = buffer
            attachment.startOfVertexSampleIndex = 0
            attachment.endOfVertexSampleIndex = 1
            attachment.startOfFragmentSampleIndex = 2
            attachment.endOfFragmentSampleIndex = 3
        }
        guard let command = queue.makeCommandBuffer(),
              let encoder = command.makeRenderCommandEncoder(descriptor: copy)
        else { throw CaptureError.failed("render encoder") }
        command.label = operation
        encoder.setRenderPipelineState(pipeline)
        encode(encoder)
        encoder.endEncoding()
        try submit(command, operation: operation, type: "render", details: [
            "pipeline": pipeline.label ?? "", "stage_order": ["vertex", "fragment"]
        ])
    }

    func blit(operation: String, requestedBytes: Int, encode: (MTLBlitCommandEncoder) -> Void) throws {
        let pass = MTLBlitPassDescriptor()
        if let buffer = sample {
            let attachment = pass.sampleBufferAttachments[0]!
            attachment.sampleBuffer = buffer
            attachment.startOfEncoderSampleIndex = 0
            attachment.endOfEncoderSampleIndex = 1
        }
        guard let command = queue.makeCommandBuffer(),
              let encoder = command.makeBlitCommandEncoder(descriptor: pass)
        else { throw CaptureError.failed("blit encoder") }
        command.label = operation
        encode(encoder)
        encoder.endEncoding()
        try submit(command, operation: operation, type: "blit", details: ["requested_bytes": requestedBytes])
    }

    private func submit(_ command: MTLCommandBuffer, operation: String, type: String,
                        details: [String: Any]) throws {
        let submit = CACurrentMediaTime()
        command.commit()
        let wait = CACurrentMediaTime()
        command.waitUntilCompleted()
        let completed = CACurrentMediaTime()
        guard command.status == .completed else { throw CaptureError.failed("command failed") }
        guard let stream = stream, let sample = sample else { return }
        guard let data = try sample.resolveCounterRange(0..<(type == "render" ? 4 : 2)) else {
            throw CaptureError.failed("counter resolution")
        }
        let values = data.withUnsafeBytes { Array($0.bindMemory(to: UInt64.self)) }
        let device = queue.device
        guard command.gpuStartTime > 0 && command.gpuEndTime >= command.gpuStartTime,
              !values.isEmpty, !values.contains(UInt64.max) else {
            throw CaptureError.failed("unavailable device time or counter data")
        }
        var event: [String: Any] = [
            "kind": "value", "name": "gpu_execution", "unit": "s", "scope": "command_buffer",
            "value": command.gpuEndTime - command.gpuStartTime,
            "pid": ProcessInfo.processInfo.processIdentifier, "operation": operation,
            "device": device.name, "registry_id": device.registryID, "queue": queue.label ?? "",
            "submit_s": submit, "wait_begin_s": wait, "wait_end_s": completed,
            "gpu_start_s": command.gpuStartTime, "gpu_end_s": command.gpuEndTime,
            "kernel_start_s": command.kernelStartTime, "kernel_end_s": command.kernelEndTime,
            "counter_scope": type + "_encoder", "counter_set": setName,
            "raw_uint64_samples": values, "counter_bytes": data.base64EncodedString(),
            "available_counter_sets": counters.map {
                ["name": $0.name, "counters": $0.counters.map { $0.name }] as [String: Any]
            },
        ]
        event.merge(details) { current, _ in current }
        var line = try JSONSerialization.data(withJSONObject: event)
        line.append(10)
        try stream.write(contentsOf: line)
    }
}
