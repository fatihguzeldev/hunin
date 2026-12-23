import Foundation
import Metal

func run() throws {
    let mode = CommandLine.arguments.dropFirst().first ?? "baseline"
    guard ["baseline", "mixed", "small", "changed", "strided", "arithmetic"].contains(mode) else {
        throw CaptureError.failed("expected baseline, mixed, small, changed, strided or arithmetic")
    }
    guard let device = MTLCreateSystemDefaultDevice(),
        let queue = device.makeCommandQueue(),
        let secondQueue = device.makeCommandQueue()
    else { throw CaptureError.unavailable("Metal device") }
    let mixed = mode == "mixed" || mode == "small" || mode == "changed"
    let count = 65536
    let rounds: UInt32 = mode == "arithmetic" ? 64 : 0
    let stride: UInt32 = mode == "strided" ? 17 : 1
    queue.label = "probe"
    secondQueue.label = "probe"
    let library = try device.makeLibrary(
        source: """
            #include <metal_stdlib>
            using namespace metal;
            kernel void add(device uint *values [[buffer(0)]], constant uint &stride [[buffer(1)]],
                            constant uint &rounds [[buffer(2)]], uint tid [[thread_position_in_grid]]) {
                uint i = tid * stride % 65536u;
                uint value = values[i] + 777u;
                for (uint j = 0; j < rounds; j++) value = value * 1664525u + 1013904223u;
                values[i] = value;
            }
            vertex float4 triangle(uint id [[vertex_id]]) {
                return float4(id == 1 ? 3.0 : -1.0, id == 2 ? 3.0 : -1.0, 0.0, 1.0);
            }
            fragment float4 solid(constant uint &paint [[buffer(0)]]) {
                return paint == 0u ? float4(1, 0, 0, 1) : float4(0, 1, 0, 1);
            }
            """, options: nil)
    let desc = MTLComputePipelineDescriptor()
    desc.computeFunction = library.makeFunction(name: "add")
    desc.label = "add"
    let pipeline = try device.makeComputePipelineState(descriptor: desc, options: [], reflection: nil)
    let render = MTLRenderPipelineDescriptor()
    render.label = "triangle"
    render.vertexFunction = library.makeFunction(name: "triangle")
    render.fragmentFunction = library.makeFunction(name: "solid")
    render.colorAttachments[0].pixelFormat = .rgba8Unorm
    render.colorAttachments[0].isBlendingEnabled = true
    render.colorAttachments[0].sourceRGBBlendFactor = .one
    render.colorAttachments[0].destinationRGBBlendFactor = .one
    let renderPipeline = try device.makeRenderPipelineState(descriptor: render)
    let texture = MTLTextureDescriptor.texture2DDescriptor(
        pixelFormat: .rgba8Unorm,
        width: 64, height: 64, mipmapped: false)
    texture.usage = .renderTarget
    let capture = try HuninMetal(queue: queue)
    let second = try HuninMetal(queue: secondQueue, sharing: capture)
    try capture.prepare()

    func encode(_ encoder: MTLComputeCommandEncoder, _ buffer: MTLBuffer) {
        var s = stride
        var r = rounds
        encoder.setBuffer(buffer, offset: 0, index: 0)
        encoder.setBytes(&s, length: 4, index: 1)
        encoder.setBytes(&r, length: 4, index: 2)
        encoder.dispatchThreads(
            MTLSize(width: count, height: 1, depth: 1),
            threadsPerThreadgroup: MTLSize(width: 128, height: 1, depth: 1))
    }
    var checksum: UInt32 = 0
    for passIndex in 0..<capture.passCount {
        let width = mode == "small" || (mode == "changed" && passIndex > 0) ? 32 : 64
        try capture.begin(
            pass: passIndex,
            workload: [
                "input": "uint32[65536] = index + 1000", "stride": stride, "rounds": rounds,
                "grid": [count, 1, 1], "block": [128, 1, 1],
                "state": "new shared buffers, caches uncontrolled",
                "mixed": mixed, "draws": 2, "attachment": [64, 64], "second_draw_width": width,
            ])
        guard let color = device.makeTexture(descriptor: texture),
            let destination = device.makeBuffer(length: 64 * 64 * 4, options: .storageModeShared)
        else { throw CaptureError.failed("render target") }
        var inputs: [MTLBuffer] = []
        for _ in 0..<(mixed ? 3 : 2) {
            guard let value = device.makeBuffer(length: count * 4, options: .storageModeShared)
            else { throw CaptureError.failed("shared buffer") }
            let values = value.contents().assumingMemoryBound(to: UInt32.self)
            for i in 0..<count { values[i] = UInt32(1000 + i) }
            inputs.append(value)
        }
        let resources: [MTLResource] = [color, destination] + inputs
        for resource in resources { try capture.resource(resource, operation: "allocation") }

        let work = inputs
        let errors = NSLock()
        var failure: Error?
        DispatchQueue.concurrentPerform(iterations: 2) { i in
            do {
                try (i == 0 ? capture : second).compute(
                    pipeline, operation: "dispatch-\(i+1)",
                    requestedBytes: count * 8, resources: [work[i]]
                ) { encoder in
                    encode(encoder, work[i])
                }
            } catch {
                errors.lock()
                failure = error
                errors.unlock()
            }
        }
        if let failure = failure { throw failure }
        let pass = MTLRenderPassDescriptor()
        pass.colorAttachments[0].texture = color
        pass.colorAttachments[0].loadAction = .clear
        pass.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 0)
        pass.colorAttachments[0].storeAction = .store
        let widths = [64, width]
        let draws: [[String: Any]] = widths.enumerated().map { i, w in
            ["ordinal": i, "primitive": "triangle", "vertices": 3, "scissor": [0, 0, w, 64]]
        }
        let rendered = try capture.render(
            renderPipeline, pass: pass, operation: "render-1", draws: draws,
            compute: mixed ? pipeline : nil, computeBytes: mixed ? count * 8 : nil,
            computeResources: mixed ? [work[2]] : [],
            thenEncode: { encode($0, work[2]) }
        ) { encoder in
            for (i, w) in widths.enumerated() {
                var paint = UInt32(i)
                encoder.setFragmentBytes(&paint, length: 4, index: 0)
                encoder.setScissorRect(MTLScissorRect(x: 0, y: 0, width: w, height: 64))
                encoder.drawPrimitives(type: .triangle, vertexStart: 0, vertexCount: 3)
            }
        }
        try capture.blit(
            operation: "transfer-1", requestedBytes: 64 * 64 * 4,
            source: color, destination: destination, afterHostWait: rendered
        ) { encoder in
            encoder.copy(
                from: color, sourceSlice: 0, sourceLevel: 0, sourceOrigin: MTLOrigin(),
                sourceSize: MTLSize(width: 64, height: 64, depth: 1), to: destination, destinationOffset: 0,
                destinationBytesPerRow: 64 * 4, destinationBytesPerImage: 64 * 64 * 4)
        }
        let image = UnsafeBufferPointer(
            start: destination.contents().assumingMemoryBound(to: UInt32.self), count: 64 * 64)
        // Red + green must produce yellow exactly where the two draws overlap.
        var imageSum: UInt64 = 0
        for (i, pixel) in image.enumerated() {
            let expected: UInt32 = i % 64 < width ? 0xff00_ffff : 0xff00_00ff
            guard pixel == expected else { throw CaptureError.failed("render mismatch") }
            imageSum += UInt64(pixel)
        }
        for buffer in inputs {
            let values = buffer.contents().assumingMemoryBound(to: UInt32.self)
            for i in 0..<count {
                var expected = UInt32(1777 + i)
                for _ in 0..<rounds { expected = expected &* 1_664_525 &+ 1_013_904_223 }
                guard values[i] == expected else { throw CaptureError.failed("compute mismatch") }
            }
            checksum = values[0]
        }
        for resource in resources { try capture.resource(resource, operation: "release") }
        try capture.finish(checks: [
            "all_elements": true, "first": checksum,
            "checked_elements": inputs.count * count, "checked_pixels": image.count,
            "overlap_pixels": width * 64, "rgba8_word_sum": imageSum,
        ])
    }
    print(checksum)
}

do { try run() } catch {
    FileHandle.standardError.write(Data("\(error)\n".utf8))
    exit(1)
}
