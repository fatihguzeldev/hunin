import Foundation
import Metal
import QuartzCore

enum CaptureError: Error {
    case unavailable(String)
    case failed(String)
}

// Queue and pipeline identities follow object lifetime, not display labels or
// addresses. A launch shares one writer and completes its preparation once.
private final class MetalSession {
    private let lock = NSLock()
    private let objects = NSMapTable<AnyObject, NSString>(
        keyOptions: [.weakMemory, .objectPointerPersonality], valueOptions: .strongMemory)
    private var stream: FileHandle?
    private(set) var withdrawal: String?
    var pass = 0
    var workload: [String: Any] = [:]
    let execution = UUID().uuidString

    init(path: String?) throws {
        stream = try path.map { try FileHandle(forWritingTo: URL(fileURLWithPath: $0)) }
    }

    // All queues share the same decision. An optional sampler that could
    // not arm provides no stream and never authorizes an extra execution.
    func decline(_ error: Error) throws {
        try stream?.close()
        stream = nil
        withdrawal = "!metal.compute \(String(describing: error).prefix(512))\n"
    }

    func identity(_ object: AnyObject) -> String {
        lock.lock()
        defer { lock.unlock() }
        if let key = objects.object(forKey: object) { return key as String }
        let key = UUID().uuidString
        objects.setObject(key as NSString, forKey: object)
        return key
    }

    func write(_ event: [String: Any]) throws {
        guard stream != nil else { return }
        var row = event
        row["pid"] = ProcessInfo.processInfo.processIdentifier
        row["pass"] = pass
        row["pass_order"] = pass
        row["execution"] = "\(execution)/\(pass)"
        row["replay"] = pass > 0
        row["workload_state"] = workload
        row["decoder"] = "metal-stage-v2"
        var line = try JSONSerialization.data(withJSONObject: row)
        line.append(10)
        lock.lock()
        defer { lock.unlock() }
        try stream?.write(contentsOf: line)
    }
}

final class HuninMetal {
    private let session: MetalSession
    private let submitLock = NSLock()
    let queue: MTLCommandQueue
    let counters: [MTLCounterSet]
    private let sets: [String]
    private let buffers: [MTLCounterSampleBuffer]
    var passCount: Int { session.withdrawal == nil ? sets.count : 1 }
    var setName: String { sets[session.pass] }
    var sample: MTLCounterSampleBuffer? {
        buffers.isEmpty || session.withdrawal != nil ? nil : buffers[session.pass]
    }

    init(queue: MTLCommandQueue, sharing other: HuninMetal? = nil) throws {
        self.queue = queue
        let env = ProcessInfo.processInfo.environment
        let device = queue.device
        counters = device.counterSets ?? []
        session = try other?.session ?? MetalSession(path: env["HUNIN_STREAM"])
        guard env["HUNIN_STREAM"] != nil else {
            sets = [MTLCommonCounterSet.timestamp.rawValue]
            buffers = []
            return
        }
        if let other = other {
            guard other.queue.device.registryID == device.registryID, other.queue !== queue else {
                throw CaptureError.failed("expected another queue on the prepared device")
            }
        }
        if let raw = env["HUNIN_GPU_PASSES"] {
            sets = try JSONDecoder().decode([String].self, from: Data(raw.utf8))
        } else {
            sets = [env["HUNIN_METAL_SET"] ?? MTLCommonCounterSet.timestamp.rawValue]
        }
        guard (1...32).contains(sets.count) else { throw CaptureError.failed("invalid pass count") }
        var samples: [MTLCounterSampleBuffer] = []
        if session.withdrawal == nil {
            do {
                guard device.supportsCounterSampling(.atStageBoundary)
                else { throw CaptureError.unavailable("stage sampling") }
                for name in sets {
                    guard let set = counters.first(where: { $0.name == name })
                    else { throw CaptureError.unavailable("counter set \(name)") }
                    let desc = MTLCounterSampleBufferDescriptor()
                    desc.counterSet = set
                    desc.sampleCount = 6
                    desc.storageMode = .shared
                    samples.append(try device.makeCounterSampleBuffer(descriptor: desc))
                }
            } catch {
                guard env["HUNIN_OPTIONAL"] == "metal.compute" else { throw error }
                try session.decline(error)
                samples.removeAll()
            }
        }
        buffers = samples
    }

    func prepare() throws {
        let env = ProcessInfo.processInfo.environment
        guard env["HUNIN_STREAM"] != nil else { return }
        let device = queue.device
        for gpu in MTLCopyAllDevices() {
            try session.write([
                "kind": "gpu.activity", "name": "Metal device", "scope": "visible device",
                "device": gpu.name, "registry_id": gpu.registryID,
                "os": ProcessInfo.processInfo.operatingSystemVersionString,
                "selected": gpu.registryID == device.registryID,
                "unified_memory": gpu.hasUnifiedMemory,
                "max_threadgroup_bytes": gpu.maxThreadgroupMemoryLength,
                "max_threads_per_threadgroup": [
                    gpu.maxThreadsPerThreadgroup.width, gpu.maxThreadsPerThreadgroup.height,
                    gpu.maxThreadsPerThreadgroup.depth,
                ],
                "stage_sampling": gpu.supportsCounterSampling(.atStageBoundary),
                "draw_sampling": gpu.supportsCounterSampling(.atDrawBoundary),
                "tile_sampling": gpu.supportsCounterSampling(.atTileDispatchBoundary),
                "blit_sampling": gpu.supportsCounterSampling(.atBlitBoundary),
                "dispatch_sampling": gpu.supportsCounterSampling(.atDispatchBoundary),
                "available_counter_sets": (gpu.counterSets ?? []).map {
                    ["name": $0.name, "counters": $0.counters.map { $0.name }] as [String: Any]
                },
            ])
        }
        guard let readyPath = env["HUNIN_READY"], let gatePath = env["HUNIN_GO"],
            let limit = Double(env["HUNIN_PREPARATION_MS"] ?? ""), limit > 0, limit <= 86_400_000,
            !FileManager.default.fileExists(atPath: gatePath),
            !FileManager.default.fileExists(atPath: readyPath)
        else { throw CaptureError.failed("invalid or stale launch") }
        let ready = URL(fileURLWithPath: readyPath)
        let gate = URL(fileURLWithPath: gatePath)
        let deadline = CACurrentMediaTime() + limit / 1000
        try (session.withdrawal ?? device.name).write(to: ready, atomically: true, encoding: .utf8)
        while true {
            guard CACurrentMediaTime() < deadline, getppid() != 1,
                FileManager.default.fileExists(atPath: ready.path)
            else {
                throw CaptureError.failed("owner gone or preparation expired")
            }
            if (try? String(contentsOf: gate, encoding: .utf8)) == "release" { break }
            Thread.sleep(forTimeInterval: 0.001)
        }
    }

    func begin(pass: Int, workload: [String: Any]) throws {
        guard (0..<passCount).contains(pass), session.pass == pass else {
            throw CaptureError.failed("unexpected pass order")
        }
        session.workload = workload
    }

    func finish(checks: [String: Any]) throws {
        guard session.pass < passCount else { throw CaptureError.failed("uncounted pass") }
        try session.write(["kind": "event", "name": "gpu_pass_end", "complete": true, "checks": checks])
        session.pass += 1
    }

    func resource(_ resource: MTLResource, operation: String) throws {
        try session.write([
            "kind": "gpu.resource", "scope": "declared ownership", "name": operation,
            "memory_event": operation, "resource": session.identity(resource), "resource_generation": 0,
            "context": queue.device.registryID, "device": queue.device.name,
            "storage_mode": resource.storageMode.rawValue,
            "allocation_bytes": resource.allocatedSize, "clock": "CACurrentMediaTime",
            "source_ns": UInt64(CACurrentMediaTime() * 1e9),
        ])
    }

    private func computeDetails(
        _ pipeline: MTLComputePipelineState, _ resources: [MTLResource], _ bytes: Int?
    ) throws -> [String: Any] {
        var details: [String: Any] = [
            "counter_scope": "compute_encoder",
            "pipeline_id": session.identity(pipeline),
            "pipeline": pipeline.label ?? "", "thread_execution_width": pipeline.threadExecutionWidth,
            "max_threads": pipeline.maxTotalThreadsPerThreadgroup,
            "static_threadgroup_bytes": pipeline.staticThreadgroupMemoryLength,
        ]
        if let bytes = bytes {
            guard bytes >= 0 else { throw CaptureError.failed("invalid requested bytes") }
            details["requested_bytes"] = bytes
        }
        if !resources.isEmpty {
            details["declared_resources"] = resources.map { session.identity($0) }
            if resources.allSatisfy({ $0.storageMode == .shared }) {
                details["memory_event"] = "shared_access"
            }
        }
        return details
    }

    func compute(
        _ pipeline: MTLComputePipelineState, operation: String,
        requestedBytes: Int? = nil, resources: [MTLResource] = [],
        encode: (MTLComputeCommandEncoder) -> Void
    ) throws {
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
        try submit(
            command, operation: operation, type: "compute",
            details: computeDetails(pipeline, resources, requestedBytes))
    }

    @discardableResult
    func render(
        _ pipeline: MTLRenderPipelineState, pass: MTLRenderPassDescriptor, operation: String,
        draws: [[String: Any]] = [],
        compute: MTLComputePipelineState? = nil,
        computeBytes: Int? = nil, computeResources: [MTLResource] = [],
        thenEncode: ((MTLComputeCommandEncoder) -> Void)? = nil,
        encode: (MTLRenderCommandEncoder) -> Void
    ) throws -> String? {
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
        var details: [String: Any] = [
            "pipeline_id": session.identity(pipeline),
            "pipeline": pipeline.label ?? "", "stage_order": ["vertex", "fragment"],
            "tile_width": encoder.tileWidth, "tile_height": encoder.tileHeight,
        ]
        encoder.endEncoding()
        if !draws.isEmpty { details["declared_draws"] = draws }
        var targets: [[String: Any]] = []
        for i in 0..<8 {
            guard let color = copy.colorAttachments[i], let texture = color.texture else { continue }
            targets.append([
                "slot": i, "resource": session.identity(texture),
                "texture_width": texture.width, "texture_height": texture.height,
                "mip": color.level, "slice": color.slice, "sample_count": texture.sampleCount,
                "pixel_format": texture.pixelFormat.rawValue, "storage_mode": texture.storageMode.rawValue,
                "load_action": color.loadAction.rawValue, "store_action": color.storeAction.rawValue,
            ])
        }
        details["color_attachments"] = targets
        if let compute = compute, let thenEncode = thenEncode {
            let computePass = MTLComputePassDescriptor()
            if let buffer = sample {
                let counters = computePass.sampleBufferAttachments[0]!
                counters.sampleBuffer = buffer
                counters.startOfEncoderSampleIndex = 4
                counters.endOfEncoderSampleIndex = 5
            }
            guard let next = command.makeComputeCommandEncoder(descriptor: computePass) else {
                throw CaptureError.failed("mixed compute encoder")
            }
            next.setComputePipelineState(compute)
            thenEncode(next)
            next.endEncoding()
            details["additional_encoder"] = try computeDetails(compute, computeResources, computeBytes)
        }
        return try submit(command, operation: operation, type: "render", details: details)
    }

    func blit(
        operation: String, requestedBytes: Int,
        source: MTLResource? = nil, destination: MTLResource? = nil,
        afterHostWait: String? = nil,
        encode: (MTLBlitCommandEncoder) -> Void
    ) throws {
        guard requestedBytes >= 0 else { throw CaptureError.failed("invalid requested bytes") }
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
        var details: [String: Any] = ["requested_bytes": requestedBytes, "memory_event": "blit"]
        if let previous = afterHostWait {
            details["dependencies"] = [["command_buffer": previous, "ordering": "producer-declared host wait"]]
        }
        for (role, resource) in [("source_memory", source), ("destination_memory", destination)] {
            if let resource = resource {
                details[role] =
                    [
                        "resource": session.identity(resource),
                        "storage_mode": resource.storageMode.rawValue,
                        "allocated_bytes": resource.allocatedSize,
                        "authority": "declared by encoder caller",
                    ] as [String: Any]
            }
        }
        try submit(command, operation: operation, type: "blit", details: details)
    }

    // Keep the host bracket even if the device and host use unrelated ticks.
    private func sampleClocks() -> [String: UInt64] {
        let begin = UInt64(CACurrentMediaTime() * 1e9)
        let pair = queue.device.sampleTimestamps()
        let end = UInt64(CACurrentMediaTime() * 1e9)
        return ["host_before_ns": begin, "host_after_ns": end, "cpu": pair.cpu, "gpu": pair.gpu]
    }

    @discardableResult
    private func submit(
        _ command: MTLCommandBuffer, operation: String, type: String,
        details: [String: Any]
    ) throws -> String? {
        // One sample buffer per instrument. Separate queues may overlap.
        submitLock.lock()
        defer { submitLock.unlock() }
        let before = sample == nil ? nil : sampleClocks()
        let submit = CACurrentMediaTime()
        command.commit()
        let wait = CACurrentMediaTime()
        command.waitUntilCompleted()
        let completed = CACurrentMediaTime()
        guard command.status == .completed else { throw CaptureError.failed("command failed") }
        guard let sample = sample, let before = before else { return nil }
        let after = sampleClocks()
        let primaryCount = type == "render" ? 4 : 2
        let data = (try? sample.resolveCounterRange(0..<primaryCount)) ?? Data()
        let values = data.withUnsafeBytes { Array($0.bindMemory(to: UInt64.self)) }
        let device = queue.device
        guard command.gpuStartTime > 0 && command.gpuEndTime >= command.gpuStartTime else {
            throw CaptureError.failed("unavailable device time or counter data")
        }
        // Common result structs include error sentinels for absent fields.
        let layout: [String]
        switch setName {
        case MTLCommonCounterSet.timestamp.rawValue: layout = ["GPUTimestamp"]
        case MTLCommonCounterSet.stageUtilization.rawValue:
            layout = [
                "TotalCycles", "VertexCycles", "TessellationCycles", "PostTessellationCycles",
                "FragmentCycles", "RenderTargetWriteCycles",
            ]
        case MTLCommonCounterSet.statistic.rawValue:
            layout = [
                "TessellationInputPatches", "VertexInvocations", "PostTessellationVertexInvocations",
                "ClipperInvocations", "ClipperPrimitivesOut", "FragmentInvocations", "FragmentsPassed",
                "KernelInvocations",
            ]
        default: layout = counters.first(where: { $0.name == setName })?.counters.map { $0.name } ?? []
        }
        let available = Set(counters.first(where: { $0.name == setName })?.counters.map { $0.name } ?? [])
        func usable(_ values: [UInt64], count: Int, bytes: Int) -> Bool {
            guard !available.isEmpty, available.isSubset(of: Set(layout)),
                Set(layout).count == layout.count, values.count == count * layout.count,
                bytes == values.count * MemoryLayout<UInt64>.size
            else {
                return false
            }
            if setName == MTLCommonCounterSet.timestamp.rawValue {
                return stride(from: 0, to: count, by: 2).allSatisfy {
                    values[$0] <= values[$0 + 1] && values[$0 + 1] != UInt64.max
                }
            }
            return values.enumerated().allSatisfy { i, value in
                !available.contains(layout[i % layout.count]) || value != UInt64.max
            }
        }
        let invocation = UUID().uuidString
        var thread: UInt64 = 0
        guard pthread_threadid_np(nil, &thread) == 0 else { throw CaptureError.failed("thread identity") }
        var event: [String: Any] = [
            "kind": "value", "name": "gpu_execution", "unit": "s", "scope": "command_buffer",
            "value": command.gpuEndTime - command.gpuStartTime,
            "pid": ProcessInfo.processInfo.processIdentifier, "operation": operation,
            "device": device.name, "registry_id": device.registryID, "queue": queue.label ?? "",
            "queue_id": session.identity(queue), "worker": thread,
            "operation_id": invocation, "event_id": invocation, "command_buffer": invocation,
            "replay_key": session.identity(queue) + "/" + type + "/" + operation,
            "encoder": invocation + "/0", "clock_samples": [before, after],
            "counter_layout": layout, "context": device.registryID,
            "clock": "CACurrentMediaTime", "start_ns": UInt64(command.gpuStartTime * 1e9),
            "end_ns": UInt64(command.gpuEndTime * 1e9),
            "complete": usable(values, count: primaryCount, bytes: data.count),
            "counter_status": values.contains(UInt64.max) ? "sentinels present" : "sampled",
            "sampling_effect": "two paired timestamp reads and a synchronous wait per command buffer",
            "unified_memory": device.hasUnifiedMemory,
            "device_allocated_bytes_after": device.currentAllocatedSize,
            "recommended_working_set_bytes": device.recommendedMaxWorkingSetSize,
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
        if var extra = event["additional_encoder"] as? [String: Any] {
            let data = (try? sample.resolveCounterRange(4..<6)) ?? Data()
            extra["encoder"] = invocation + "/1"
            let values = data.withUnsafeBytes { Array($0.bindMemory(to: UInt64.self)) }
            extra["raw_uint64_samples"] = values
            if !usable(values, count: 2, bytes: data.count) { event["complete"] = false }
            extra["counter_bytes"] = data.base64EncodedString()
            event["additional_encoder"] = extra
        }
        try session.write(event)
        return invocation
    }
}
