// Native iOS Apple Metal GPU Compute Module v3 (Swift) for LeftAFewThingsOut Mobile
// Optimization Pass #2:
//   - Single-MTLCommandBuffer dual-kernel dispatch (encodes BOTH a000215 + a085053 into 1 GPU submit,
//     cutting CPU<->GPU synchronization latency in half!).
//   - Separate persistent storageModeShared hit & counter buffers per kernel (zero allocation churn).
//   - Hardware threadExecutionWidth-aligned threadgroups for Apple A/M-series GPUs.
import Foundation
import Metal

@objc(MetalHunterModule)
class MetalHunterModule: NSObject {
  private let device: MTLDevice? = MTLCreateSystemDefaultDevice()
  private lazy var commandQueue: MTLCommandQueue? = device?.makeCommandQueue()
  private lazy var library: MTLLibrary? = device?.makeDefaultLibrary()
  private var pipelineCache: [String: MTLComputePipelineState] = [:]

  private lazy var cntBuf215: MTLBuffer? = device?.makeBuffer(
    length: MemoryLayout<UInt32>.size,
    options: .storageModeShared
  )
  private lazy var hitBuf215: MTLBuffer? = device?.makeBuffer(
    length: 64 * MemoryLayout<UInt64>.size,
    options: .storageModeShared
  )
  private lazy var cntBuf085: MTLBuffer? = device?.makeBuffer(
    length: MemoryLayout<UInt32>.size,
    options: .storageModeShared
  )
  private lazy var hitBuf085: MTLBuffer? = device?.makeBuffer(
    length: 64 * MemoryLayout<UInt64>.size,
    options: .storageModeShared
  )

  @objc
  static func requiresMainQueueSetup() -> Bool { false }

  private func cachedPipeline(_ name: String) throws -> MTLComputePipelineState? {
    if let existing = pipelineCache[name] { return existing }
    guard let dev = device, let lib = library, let fn = lib.makeFunction(name: name) else {
      return nil
    }
    let pso = try dev.makeComputePipelineState(function: fn)
    pipelineCache[name] = pso
    return pso
  }

  private func readHits(cntBuf: MTLBuffer, hitBuf: MTLBuffer) -> [String] {
    let nHits = min(64, Int(cntBuf.contents().load(as: UInt32.self)))
    if nHits == 0 { return [] }
    var out: [String] = []
    out.reserveCapacity(nHits)
    let ptr = hitBuf.contents().bindMemory(to: UInt64.self, capacity: 64)
    for i in 0..<nHits { out.append(String(ptr[i])) }
    return out
  }

  @objc(getDeviceName:rejecter:)
  func getDeviceName(
    _ resolve: @escaping RCTPromiseResolveBlock,
    rejecter reject: @escaping RCTPromiseRejectBlock
  ) {
    if let dev = device {
      resolve(dev.name)
    } else {
      reject("NO_METAL", "Metal GPU unavailable on this device", nil)
    }
  }

  @objc(dispatchBatch:startA085053:batchSize:resolver:rejecter:)
  func dispatchBatch(
    _ startA000215Str: String,
    startA085053 startA085053Str: String,
    batchSize: NSNumber,
    resolver resolve: @escaping RCTPromiseResolveBlock,
    rejecter reject: @escaping RCTPromiseRejectBlock
  ) {
    guard
      let queue = commandQueue,
      let c215 = cntBuf215, let h215 = hitBuf215,
      let c085 = cntBuf085, let h085 = hitBuf085
    else {
      reject("NO_METAL", "Metal pipeline not initialized", nil)
      return
    }
    let t0 = Date()
    let count = max(1024, batchSize.intValue)
    var base1 = (UInt64(startA000215Str) ?? 50_000_000_001) | 1
    var base2 = UInt64(startA085053Str) ?? 50_000_000_000

    do {
      guard
        let pso1 = try cachedPipeline("mobile_hunt_a000215"),
        let pso2 = try cachedPipeline("mobile_hunt_a085053"),
        let cmd = queue.makeCommandBuffer(),
        let enc = cmd.makeComputeCommandEncoder()
      else {
        reject("NO_METAL", "Failed to build Metal compute encoder", nil)
        return
      }

      c215.contents().storeBytes(of: UInt32(0), as: UInt32.self)
      c085.contents().storeBytes(of: UInt32(0), as: UInt32.self)

      let grid = MTLSize(width: count, height: 1, depth: 1)

      // Kernel 1: oeis-a000215
      let tg1 = MTLSize(width: min(pso1.maxTotalThreadsPerThreadgroup, max(32, max(pso1.threadExecutionWidth, 256))), height: 1, depth: 1)
      enc.setComputePipelineState(pso1)
      enc.setBytes(&base1, length: MemoryLayout<UInt64>.size, index: 0)
      enc.setBuffer(c215, offset: 0, index: 1)
      enc.setBuffer(h215, offset: 0, index: 2)
      enc.dispatchThreads(grid, threadsPerThreadgroup: tg1)

      // Kernel 2: oeis-a085053 (encoded in the SAME command buffer -> 1 sync!)
      let tg2 = MTLSize(width: min(pso2.maxTotalThreadsPerThreadgroup, max(32, max(pso2.threadExecutionWidth, 256))), height: 1, depth: 1)
      enc.setComputePipelineState(pso2)
      enc.setBytes(&base2, length: MemoryLayout<UInt64>.size, index: 0)
      enc.setBuffer(c085, offset: 0, index: 1)
      enc.setBuffer(h085, offset: 0, index: 2)
      enc.dispatchThreads(grid, threadsPerThreadgroup: tg2)

      enc.endEncoding()
      cmd.commit()
      cmd.waitUntilCompleted()

      let out215 = readHits(cntBuf: c215, hitBuf: h215)
      let out085 = readHits(cntBuf: c085, hitBuf: h085)
      let ms = Int(Date().timeIntervalSince(t0) * 1000.0)
      resolve(["a000215Hits": out215, "a085053Hits": out085, "elapsedMs": max(1, ms)])
    } catch {
      reject("METAL_ERR", error.localizedDescription, error)
    }
  }
}
