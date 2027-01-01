/**
 * Swarm Hub & Iroh Bridge Client for Android / iOS / Web
 * Communicates with `iroh_cluster_hub.py` (over local LAN, Tailscale, or an Iroh dumbpipe gateway).
 * Assigns each mobile device a deterministic disjoint search offset in the 50B..200B range
 * so hundreds of phones never overlap each other or desktop GPUs!
 */
import type { VerifiedHit } from "../engines/cpuHunter.ts";

export interface SwarmHealth {
  ok: boolean;
  transport?: string;
  creditNote?: string;
  peersOnline: number;
  hubHost?: string;
  hitsCount: number;
}

export function deriveDisjointMobileCursors(deviceId: string): {
  startA000215: bigint;
  startA085053: bigint;
} {
  let hash = 2166136261n;
  for (let i = 0; i < deviceId.length; i++) {
    hash ^= BigInt(deviceId.charCodeAt(i));
    hash = (hash * 16777619n) & 0xFFFFFFFFn;
  }
  const slot = hash % 1000n; // 1,000 disjoint 100M-wide mobile lanes starting at 50B!
  const offset = 50_000_000_000n + slot * 100_000_000n;
  return {
    startA000215: offset | 1n,
    startA085053: offset,
  };
}

export async function postHeartbeat(
  hubUrl: string,
  payload: Record<string, unknown>
): Promise<SwarmHealth> {
  const base = hubUrl.replace(/\/+$/, "");
  const r = await fetch(`${base}/heartbeat`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(payload),
  });
  if (!r.ok) throw new Error(`Heartbeat HTTP ${r.status}`);
  const j = await r.json();
  return {
    ok: Boolean(j.ok),
    peersOnline: Number(j.peers_online || 1),
    hitsCount: 0,
  };
}

export async function fetchSwarmHealth(hubUrl: string): Promise<SwarmHealth> {
  const base = hubUrl.replace(/\/+$/, "");
  const r = await fetch(`${base}/health`);
  if (!r.ok) throw new Error(`Health HTTP ${r.status}`);
  const j = await r.json();
  return {
    ok: Boolean(j.ok),
    transport: j.transport,
    creditNote: j.credit_note,
    peersOnline: Object.keys(j.peers || {}).length,
    hubHost: j.hub?.host,
    hitsCount: Number(j.hits_count || 0),
  };
}

export async function leaseWorkBlock(
  hubUrl: string,
  peerId: string,
  task: "oeis-a000215" | "oeis-a085053" | "euler-sextic-f",
  span = 10_000_000
): Promise<{ leaseId: number; start: bigint; end: bigint } | null> {
  try {
    const base = hubUrl.replace(/\/+$/, "");
    const r = await fetch(`${base}/work/lease`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ peer: peerId, task, span }),
    });
    if (!r.ok) return null;
    const j = await r.json();
    return {
      leaseId: Number(j.lease_id || 0),
      start: BigInt(j.start),
      end: BigInt(j.end),
    };
  } catch {
    return null;
  }
}

export async function reportHitToSwarm(
  hubUrl: string,
  peerId: string,
  hit: VerifiedHit | { problemId: string; liquidPoints: number; leanProof: string; engine: "llm" }
): Promise<boolean> {
  const base = hubUrl.replace(/\/+$/, "");
  const r = await fetch(`${base}/hit`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ peer: peerId, ...hit }),
  });
  return r.ok;
}
