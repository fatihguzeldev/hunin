import Foundation
import Metal

func run() throws {
    guard let device = MTLCreateSystemDefaultDevice(),
          let queue = device.makeCommandQueue(),
          let value = device.makeBuffer(length: 4, options: .storageModeShared)
    else { throw CaptureError.unavailable("Metal device") }
    queue.label = "probe"
    let library = try device.makeLibrary(source: """
        #include <metal_stdlib>
        using namespace metal;
        kernel void add(device uint &value [[buffer(0)]]) { value += 777; }
        """, options: nil)
    let desc = MTLComputePipelineDescriptor()
    desc.computeFunction = library.makeFunction(name: "add")
    desc.label = "add"
    let pipeline = try device.makeComputePipelineState(descriptor: desc, options: [], reflection: nil)
    let capture = try HuninMetal(queue: queue)
    let result = value.contents().assumingMemoryBound(to: UInt32.self)
    result.pointee = 223
    for i in 1...2 {
        try capture.compute(pipeline, operation: "dispatch-\(i)") { encoder in
            encoder.setBuffer(value, offset: 0, index: 0)
            let one = MTLSize(width: 1, height: 1, depth: 1)
            encoder.dispatchThreads(one, threadsPerThreadgroup: one)
        }
    }
    print(result.pointee)
}

do { try run() } catch {
    FileHandle.standardError.write(Data("\(error)\n".utf8))
    exit(1)
}
