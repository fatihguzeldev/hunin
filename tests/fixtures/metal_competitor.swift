// Independent process, same kernel name, no Hunin SDK or gate.
import Foundation
import Metal
import QuartzCore

let device = MTLCreateSystemDefaultDevice()!
let queue = device.makeCommandQueue()!
let library = try device.makeLibrary(source: """
    #include <metal_stdlib>
    using namespace metal;
    kernel void add(device uint *v [[buffer(0)]], uint i [[thread_position_in_grid]]) {
        v[i] += 1;
    }
    """, options: nil)
let pipeline = try device.makeComputePipelineState(function: library.makeFunction(name: "add")!)
let data = device.makeBuffer(length: 4096, options: .storageModeShared)!
data.contents().initializeMemory(as: UInt32.self, repeating: 0, count: 1024)
let deadline = CACurrentMediaTime() + 10
var intervals: [[Double]] = []
while !FileManager.default.fileExists(atPath: "stop") && CACurrentMediaTime() < deadline {
    autoreleasepool {
        let command = queue.makeCommandBuffer()!
        let encoder = command.makeComputeCommandEncoder()!
        encoder.setComputePipelineState(pipeline)
        encoder.setBuffer(data, offset: 0, index: 0)
        encoder.dispatchThreads(MTLSize(width: 1024, height: 1, depth: 1),
                                threadsPerThreadgroup: MTLSize(width: 128, height: 1, depth: 1))
        encoder.endEncoding()
        command.commit()
        command.waitUntilCompleted()
        precondition(command.status == .completed)
        intervals.append([command.gpuStartTime, command.gpuEndTime])
    }
    if intervals.count == 1 { try "ready".write(toFile: "ready", atomically: true, encoding: .utf8) }
}
precondition(data.contents().load(as: UInt32.self) == intervals.count)
try JSONSerialization.data(withJSONObject: intervals).write(to: URL(fileURLWithPath: "intervals"))
