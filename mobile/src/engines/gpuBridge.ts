/**
 * Cross-Platform Mobile GPU Bridge (iOS Metal + Android OpenGL ES 3.1 Compute + WebGPU)
 * Auto-selects the fastest native GPU compute backend on the user's phone/tablet and
 * double-checks every candidate witness on CPU before reporting HIT_CONFIRMED.
 */
import { NativeModules, Platform } from "react-native";
import { checkA000215, checkA085053, type VerifiedHit } from "./cpuHunter.ts";

export interface GpuDispatchResult {
  backend: "metal" | "gles-compute" | "webgpu" | "unavailable";
  deviceName: string;
  tested: number;
  elapsedMs: number;
  nextA000215: bigint;
  nextA085053: bigint;
  hits: VerifiedHit[];
}

interface NativeGpuBridge {
  getDeviceName(): Promise<string>;
  dispatchBatch(
    startA000215: string,
    startA085053: string,
    batchSize: number
  ): Promise<{ a000215Hits: string[]; a085053Hits: string[]; elapsedMs: number }>;
}

const nativeMetal: NativeGpuBridge | undefined = NativeModules?.MetalHunterModule;
const nativeAndroidGpu: NativeGpuBridge | undefined = NativeModules?.AndroidGpuHunterModule;

export async function detectGpuBackend(): Promise<{
  backend: GpuDispatchResult["backend"];
  deviceName: string;
}> {
  if (Platform.OS === "ios" && nativeMetal) {
    try {
      const name = await nativeMetal.getDeviceName();
      return { backend: "metal", deviceName: name || "Apple Metal GPU" };
    } catch {
      // fall through
    }
  }
  if (Platform.OS === "android" && nativeAndroidGpu) {
    try {
      const name = await nativeAndroidGpu.getDeviceName();
      return { backend: "gles-compute", deviceName: name || "Android GLES 3.1 Compute GPU" };
    } catch {
      // fall through
    }
  }
  // WebGPU check (Expo Web / modern mobile browsers)
  const nav = (globalThis as unknown as { navigator?: { gpu?: { requestAdapter(): Promise<{ name?: string } | null> } } }).navigator;
  if (nav?.gpu) {
    try {
      const adapter = await nav.gpu.requestAdapter();
      if (adapter) {
        return { backend: "webgpu", deviceName: adapter.name || "WebGPU Hardware Adapter" };
      }
    } catch {
      // fall through
    }
  }
  return {
    backend: "unavailable",
    deviceName:
      Platform.OS === "ios"
        ? "Metal (requires prebuild/dev-client)"
        : Platform.OS === "android"
        ? "GLES 3.1 Compute (requires prebuild/dev-client)"
        : "WebGPU unavailable",
  };
}

export async function dispatchGpuSlice(
  startA000215: bigint,
  startA085053: bigint,
  batchSize = 65536
): Promise<GpuDispatchResult> {
  const info = await detectGpuBackend();
  const bridge =
    info.backend === "metal"
      ? nativeMetal
      : info.backend === "gles-compute"
      ? nativeAndroidGpu
      : undefined;

  if (!bridge) {
    return {
      backend: "unavailable",
      deviceName: info.deviceName,
      tested: 0,
      elapsedMs: 1,
      nextA000215: startA000215,
      nextA085053: startA085053,
      hits: [],
    };
  }

  const raw = await bridge.dispatchBatch(
    startA000215.toString(),
    startA085053.toString(),
    batchSize
  );

  const hits: VerifiedHit[] = [];
  const engine = info.backend === "metal" ? "gpu-metal" : "gpu-gles";

  for (const s of raw.a000215Hits || []) {
    const n = BigInt(s);
    if (checkA000215(n)) {
      hits.push({
        problemId: "oeis-a000215",
        liquidPoints: 40,
        witness: `n=${n.toString()}`,
        engine,
        timestamp: Date.now(),
      });
    }
  }
  for (const s of raw.a085053Hits || []) {
    const n = BigInt(s);
    if (checkA085053(n)) {
      hits.push({
        problemId: "oeis-a085053",
        liquidPoints: 32,
        witness: `n=${n.toString()}`,
        engine,
        timestamp: Date.now(),
      });
    }
  }

  return {
    backend: info.backend,
    deviceName: info.deviceName,
    tested: batchSize * 2,
    elapsedMs: Math.max(1, raw.elapsedMs || 1),
    nextA000215: startA000215 + BigInt(batchSize) * 2n,
    nextA085053: startA085053 + BigInt(batchSize),
    hits,
  };
}
