/**
 * Safe swarm invite parser for mobile join flows.
 * Accepts Iroh node tickets, http(s) hub URLs, or leftafewthingsout:// deep links.
 * Rejects empty input plus anything that looks like a private key or API key.
 */

export type SwarmInviteKind = "iroh_ticket" | "http_hub" | "deep_link";

export type SwarmInviteParseResult =
  | {
      ok: true;
      kind: SwarmInviteKind;
      hubUrl?: string;
      irohTicket?: string;
      label?: string;
    }
  | { ok: false; error: string };

export interface ClusterHealthSummary {
  nodesOnline: number;
  leasesIssued: number;
  hitsCount: number;
  statusLabel: string;
}

const IROH_TICKET_RE = /^(?:endpoint|node)[A-Za-z2-7]{16,}$/;
const HEX_SECRET_RE = /^[0-9a-fA-F]{64}$/;
const SECRET_PATTERNS: RegExp[] = [
  /BEGIN\s+(?:RSA\s+|EC\s+|OPENSSH\s+|ENCRYPTED\s+)?PRIVATE KEY/i,
  /\bIROH_SECRET\b/i,
  /\bsk-ant-[A-Za-z0-9_-]{8,}/,
  /\bsk-[A-Za-z0-9_-]{16,}/,
  /\bAIza[A-Za-z0-9_-]{20,}/,
  /\bnvapi-[A-Za-z0-9_-]{8,}/,
  /\bxai-[A-Za-z0-9_-]{8,}/,
  /\bAKIA[A-Z0-9]{16}\b/,
  /\b(?:api[_-]?key|private[_-]?key|secret[_-]?key)\s*[:=]/i,
];

function fail(error: string): SwarmInviteParseResult {
  return { ok: false, error };
}

function looksLikeSecret(value: string): boolean {
  const trimmed = value.trim();
  if (HEX_SECRET_RE.test(trimmed)) return true;
  return SECRET_PATTERNS.some((re) => re.test(value));
}

function isIrohTicket(value: string): boolean {
  return IROH_TICKET_RE.test(value);
}

function parseHttpHubUrl(value: string): string | null {
  try {
    const url = new URL(value);
    if (url.protocol !== "http:" && url.protocol !== "https:") return null;
    if (!url.hostname) return null;
    if (url.username || url.password) return null;
    if (looksLikeSecret(url.href) || looksLikeSecret(url.search) || looksLikeSecret(url.hash)) {
      return null;
    }
    let secretParam = false;
    url.searchParams.forEach((param) => {
      if (looksLikeSecret(param)) secretParam = true;
    });
    if (secretParam) return null;
    return url.toString().replace(/\/$/, "") === url.origin
      ? url.origin
      : url.toString().replace(/\/+$/, "");
  } catch {
    return null;
  }
}

function optionalLabel(raw: string | null): string | undefined {
  if (raw == null) return undefined;
  const label = raw.trim();
  if (!label) return undefined;
  return label.slice(0, 64);
}

function parseDeepLink(input: string): SwarmInviteParseResult {
  let url: URL;
  try {
    url = new URL(input);
  } catch {
    return fail("Malformed deep link");
  }
  if (url.protocol !== "leftafewthingsout:") {
    return fail("Deep link must use the leftafewthingsout scheme");
  }
  const hostOrPath = (url.hostname || url.pathname.replace(/^\//, "")).toLowerCase();
  if (hostOrPath !== "connect") {
    return fail("Deep link path must be connect");
  }

  const hubRaw = url.searchParams.get("hub");
  const ticketRaw = url.searchParams.get("ticket");
  const label = optionalLabel(url.searchParams.get("label"));

  if (hubRaw && looksLikeSecret(hubRaw)) return fail("Invite contains a secret and was rejected");
  if (ticketRaw && looksLikeSecret(ticketRaw)) return fail("Invite contains a secret and was rejected");
  if (label && looksLikeSecret(label)) return fail("Invite contains a secret and was rejected");

  const hubUrl = hubRaw ? parseHttpHubUrl(hubRaw.trim()) : undefined;
  if (hubRaw && !hubUrl) return fail("Deep link hub must be an http or https URL");

  const irohTicket = ticketRaw ? ticketRaw.trim() : undefined;
  if (irohTicket && !isIrohTicket(irohTicket)) {
    return fail("Deep link ticket is not a valid Iroh node ticket");
  }

  if (!hubUrl && !irohTicket) {
    return fail("Deep link must include a hub URL or Iroh ticket");
  }

  return {
    ok: true,
    kind: "deep_link",
    ...(hubUrl ? { hubUrl } : {}),
    ...(irohTicket ? { irohTicket } : {}),
    ...(label ? { label } : {}),
  };
}

export function parseSwarmInvite(input: string): SwarmInviteParseResult {
  if (typeof input !== "string") return fail("Invite must be a string");
  const trimmed = input.trim();
  if (!trimmed) return fail("Invite is empty");
  if (looksLikeSecret(trimmed)) return fail("Invite contains a secret and was rejected");

  if (isIrohTicket(trimmed)) {
    return { ok: true, kind: "iroh_ticket", irohTicket: trimmed };
  }

  if (/^https?:\/\//i.test(trimmed)) {
    const hubUrl = parseHttpHubUrl(trimmed);
    if (!hubUrl) return fail("Hub URL is invalid or contains credentials");
    return { ok: true, kind: "http_hub", hubUrl };
  }

  if (/^leftafewthingsout:/i.test(trimmed)) {
    return parseDeepLink(trimmed);
  }

  return fail("Invite must be an Iroh node ticket, http(s) hub URL, or leftafewthingsout deep link");
}

function trimFixed(value: number, digits: number): string {
  return value.toFixed(digits).replace(/\.?0+$/, "");
}

export function formatThroughput(opsPerSec: number): string {
  if (!Number.isFinite(opsPerSec) || opsPerSec < 0) return "0 H/s";
  if (opsPerSec >= 1_000_000_000) return `${trimFixed(opsPerSec / 1_000_000_000, 2)} GH/s`;
  if (opsPerSec >= 1_000_000) return `${trimFixed(opsPerSec / 1_000_000, 2)} MH/s`;
  if (opsPerSec >= 1_000) return `${trimFixed(opsPerSec / 1_000, 2)} kH/s`;
  if (Number.isInteger(opsPerSec)) return `${opsPerSec} H/s`;
  return `${trimFixed(opsPerSec, 1)} H/s`;
}

function asFiniteNumber(value: unknown): number | null {
  if (typeof value === "number" && Number.isFinite(value)) return value;
  if (typeof value === "string" && value.trim() !== "") {
    const n = Number(value);
    if (Number.isFinite(n)) return n;
  }
  return null;
}

function nonNegativeInt(value: unknown): number {
  const n = asFiniteNumber(value);
  if (n == null || n < 0) return 0;
  return Math.floor(n);
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function summarizeClusterHealth(healthJson: unknown): ClusterHealthSummary {
  if (!isPlainObject(healthJson)) {
    return { nodesOnline: 0, leasesIssued: 0, hitsCount: 0, statusLabel: "unavailable" };
  }

  let nodesOnline = nonNegativeInt(healthJson.peers_online ?? healthJson.nodes_online ?? healthJson.nodesOnline);
  if (nodesOnline === 0 && isPlainObject(healthJson.peers)) {
    nodesOnline = Object.keys(healthJson.peers).length;
  }

  const leasesIssued = nonNegativeInt(
    healthJson.leases_issued ?? healthJson.leasesIssued
  );
  const hitsCount = nonNegativeInt(healthJson.hits_count ?? healthJson.hitsCount);

  let statusLabel = "healthy";
  if (healthJson.ok === false) statusLabel = "offline";
  else if (nodesOnline === 0) statusLabel = "idle";

  return { nodesOnline, leasesIssued, hitsCount, statusLabel };
}
