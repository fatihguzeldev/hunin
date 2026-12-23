import Foundation
import Metal

func run() throws {
    guard let device = MTLCreateSystemDefaultDevice(),
          let queue = device.makeCommandQueue(),
          let secondQueue = device.makeCommandQueue(),
          let value = device.makeBuffer(length: 4, options: .storageModeShared)
    else { throw CaptureError.unavailable("Metal device") }
    queue.label = "probe"
    secondQueue.label = "probe"
    let library = try device.makeLibrary(source: """
        #include <metal_stdlib>
        using namespace metal;
        kernel void add(device uint &value [[buffer(0)]]) { value += 777; }
        vertex float4 triangle(uint id [[vertex_id]]) {
            return float4(id == 1 ? 3.0 : -1.0, id == 2 ? 3.0 : -1.0, 0.0, 1.0);
        }
        fragment float4 solid() { return float4(1.0, 0.0, 0.0, 1.0); }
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
    let renderPipeline = try device.makeRenderPipelineState(descriptor: render)
    let texture = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .rgba8Unorm,
        width: 64, height: 64, mipmapped: false)
    texture.usage = .renderTarget
    guard let color = device.makeTexture(descriptor: texture),
          let destination = device.makeBuffer(length: 64 * 64 * 4, options: .storageModeShared)
    else { throw CaptureError.failed("render target") }
    let capture = try HuninMetal(queue: queue)
    let second = try HuninMetal(queue: secondQueue, sharing: capture)
    let result = value.contents().assumingMemoryBound(to: UInt32.self)
    result.pointee = 223
    for i in 1...2 {
        try (i == 1 ? capture : second).compute(pipeline, operation: "dispatch-\(i)") { encoder in
            encoder.setBuffer(value, offset: 0, index: 0)
            let one = MTLSize(width: 1, height: 1, depth: 1)
            encoder.dispatchThreads(one, threadsPerThreadgroup: one)
        }
    }
    let pass = MTLRenderPassDescriptor()
    pass.colorAttachments[0].texture = color
    pass.colorAttachments[0].loadAction = .clear
    pass.colorAttachments[0].storeAction = .store
    try capture.render(renderPipeline, pass: pass, operation: "render-1") { encoder in
        encoder.drawPrimitives(type: .triangle, vertexStart: 0, vertexCount: 3)
        encoder.drawPrimitives(type: .triangle, vertexStart: 0, vertexCount: 3)
    }
    try capture.blit(operation: "transfer-1", requestedBytes: 64 * 64 * 4,
                     source: color, destination: destination) { encoder in
        encoder.copy(from: color, sourceSlice: 0, sourceLevel: 0, sourceOrigin: MTLOrigin(),
            sourceSize: MTLSize(width: 64, height: 64, depth: 1), to: destination, destinationOffset: 0,
            destinationBytesPerRow: 64 * 4, destinationBytesPerImage: 64 * 64 * 4)
    }
    let image = UnsafeBufferPointer(start: destination.contents().assumingMemoryBound(to: UInt32.self), count: 64 * 64)
    guard image.allSatisfy({ $0 == 0xff0000ff }), result.pointee == 1777 else {
        throw CaptureError.failed("unexpected rendered bytes")
    }
    try capture.finish()
    print(result.pointee)
}

do { try run() } catch {
    FileHandle.standardError.write(Data("\(error)\n".utf8))
    exit(1)
}
