// Native iOS Apple Metal GPU Compute Module (Swift) for LeftAFewThingsOut Mobile
// Drop into `ios/` after `npx expo prebuild` to unlock full A-series / M-series Metal GPU throughput!
import Foundation
import Metal

@objc(MetalHunterModule)
class MetalHunterModule: NSObject {
  private let device: MTLDevice? = MTLCreateSystemDefaultDevice()
  private lazy var commandQueue: MTLCommandQueue? = device?.makeCommandQueue()
  private lazy var library: MTLLibrary? = device?.makeDefaultLibrary()

  @objc
  static func requiresMainQueueSetup() -> Bool { false }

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
    guard let dev = device, let queue = commandQueue, let lib = library else {
      reject("NO_METAL", "Metal pipeline not initialized", nil)
      return
    }
    let t0 = Date()
    let count = max(1024, batchSize.intValue)
    var base1 = UInt64(startA000215Str) ?? 50_000_000_001
    var base2 = UInt64(startA085053Str) ?? 50_000_000_000

    func runKernel(_ name: String, baseVal: inout UInt64) throws -> [String] {
      guard let fn = lib.makeFunction(name: name) else { return [] }
      let pso = try dev.makeComputePipelineState(function: fn)
      guard
        let bufCnt = dev.makeBuffer(length: MemoryLayout<UInt32>.size, options: .storageModeShared),
        let bufHits = dev.makeBuffer(length: 64 * MemoryLayout<UInt64>.size, options: .storageModeShared),
        let cmd = queue.makeCommandBuffer(),
        let enc = cmd.makeComputeCommandEncoder()
      else { return [] }

      bufCnt.contents().storeBytes(of: UInt32(0), as: UInt32.self)
      enc.setComputePipelineState(pso)
      enc.setBytes(&baseVal, length: MemoryLayout<UInt64>.size, index: 0)
      enc.setBuffer(bufCnt, offset: 0, index: 1)
      enc.setBuffer(bufHits, offset: 0, index: 2)
      let tg = MTLSize(width: min(pso.maxTotalThreadsPerThreadgroup, 256), height: 1, depth: 1)
      let grid = MTLSize(width: count, height: 1, depth: 1)
      enc.dispatchThreads(grid, threadsPerThreadgroup: tg)
      enc.endEncoding()
      cmd.commit()
      cmd.waitUntilCompleted()

      let nHits = min(64, Int(bufCnt.contents().load(as: UInt32.self)))
      var out: [String] = []
      let ptr = bufHits.contents().bindMemory(to: UInt64.self, capacity: 64)
      for i in 0..<nHits { out.append(String(ptr[i])) }
      return out
    }

    do {
      let h1 = try runKernel("mobile_hunt_a000215", baseVal: &base1)
      let h2 = try runKernel("mobile_hunt_a085053", baseVal: &base2)
      let ms = Int(Date().timeIntervalSince(t0) * 1000.0)
      resolve(["a000215Hits": h1, "a085053Hits": h2, "elapsedMs": max(1, ms)])
    } catch {
      reject("METAL_ERR", error.localizedDescription, error)
    }
  }
}
