/**
 * Public Contributor Node Protocol v3 client for Android / iOS / Web.
 * Talks to `iroh_cluster_hub.py` (`/public/*`) so a phone can register, lease a
 * disjoint 404-verified root, and submit a candidate Lean proof.
 *
 * BYO-LLM boundary: local provider API keys stay on-device. This client never
 * reads, stores, or transmits GEMINI/ANTHROPIC/OPENAI (or similar) secrets.
 * Only the hub-issued `node_token` is sent, as `Authorization: Bearer`.
 */

export interface ProtocolEconomics {
  epoch: string;
  currentFeeBps: number;
  plannedSteadyFeeBps: number;
  feeDenomination: string;
  settlementModel: string;
  coordinatorHandle: string;
}

export interface PublicNodeCredentials {
  nodeId: string;
  nodeToken: string;
  handle: string;
  payoutAddress?: string;
  economics?: ProtocolEconomics;
}

export interface PublicProblemLease {
  nodeId: string;
  handle: string;
  problemId: string;
  liquidPoints: number;
  codeLines: number;
  commitDate?: string;
  statementRawUrl: string;
  expiresAt: number;
  ttlSec: number;
  economics: ProtocolEconomics;
}

export interface PublicSubmissionReceipt {
  submissionId: string;
  problemId: string;
  proofSha256: string;
  status: string;
  protocolFeeBps: number;
  estimatedLiquidPoints: number;
  ledgerIndex: number;
  entryHash: string;
}

export interface PublicLeaderboardEntry {
  handle: string;
  payoutAddress: string;
  verifiedProofs: number;
  grossLiquidPoints: number;
  protocolFeePoints: number;
  netContributorCredit: number;
  lastReceiptSeq: number | string | null;
}

export interface PublicInfo {
  ok: boolean;
  protocol: string;
  economics: ProtocolEconomics;
  publicNodesOnline: number;
  publicNodesRegistered: number;
  publicQueueDepth: number;
  ledgerLength: number;
  ledgerHeadSha256: string;
  topContributors: PublicLeaderboardEntry[];
}

export type PublicFetchFn = (
  input: string,
  init?: RequestInit
) => Promise<Response>;

export type LeanValidationResult = { ok: true } | { ok: false; reason: string };

const FORBIDDEN_LEAN_PATTERNS: Array<{ re: RegExp; reason: string }> = [
  { re: /\bsorry\b/, reason: "forbidden_sorry" },
  { re: /\badmit\b/, reason: "forbidden_admit" },
  { re: /^\s*axiom\s+/m, reason: "forbidden_axiom" },
  { re: /\bnative_decide\b/, reason: "forbidden_native_decide" },
  { re: /^\s*#eval\b/m, reason: "forbidden_eval" },
];

const MAX_LEAN_BYTES = 262_144;
const MIN_LEAN_STRIPPED_CHARS = 16;

const SECRET_PATTERNS: RegExp[] = [
  /\bsk-ant-[A-Za-z0-9_-]{8,}/,
  /\bsk-[A-Za-z0-9_-]{16,}/,
  /\bAIza[A-Za-z0-9_-]{20,}/,
  /\bnvapi-[A-Za-z0-9_-]{8,}/,
  /\bxai-[A-Za-z0-9_-]{8,}/,
  /\b(?:GEMINI|ANTHROPIC|OPENAI|XAI)_API_KEY\b/i,
  /\b(?:api[_-]?key|private[_-]?key|secret[_-]?key)\s*[:=]/i,
];

function defaultFetch(): PublicFetchFn {
  return fetch;
}

function normalizeEndpoint(endpoint: string): string {
  return endpoint.replace(/\/+$/, "");
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function asString(value: unknown, fallback = ""): string {
  return typeof value === "string" ? value : fallback;
}

function asNumber(value: unknown, fallback = 0): number {
  if (typeof value === "number" && Number.isFinite(value)) return value;
  if (typeof value === "string" && value.trim() !== "") {
    const n = Number(value);
    if (Number.isFinite(n)) return n;
  }
  return fallback;
}

function looksLikeSecret(value: string): boolean {
  return SECRET_PATTERNS.some((re) => re.test(value));
}

function assertNoLocalLlmSecrets(payload: unknown): void {
  const serialized = JSON.stringify(payload);
  if (looksLikeSecret(serialized)) {
    throw new Error("Refusing to send a request that looks like it contains a local LLM API key");
  }
}

function parseEconomics(raw: unknown): ProtocolEconomics {
  const obj = isPlainObject(raw) ? raw : {};
  return {
    epoch: asString(obj.epoch, "genesis-v1"),
    currentFeeBps: asNumber(obj.current_fee_bps ?? obj.currentFeeBps, 0),
    plannedSteadyFeeBps: asNumber(obj.planned_steady_fee_bps ?? obj.plannedSteadyFeeBps, 500),
    feeDenomination: asString(obj.fee_denomination ?? obj.feeDenomination, "liquid_points_credit"),
    settlementModel: asString(
      obj.settlement_model ?? obj.settlementModel,
      "sha256-hash-chained-proof-of-useful-math"
    ),
    coordinatorHandle: asString(obj.coordinator_handle ?? obj.coordinatorHandle, "@faddat"),
  };
}

function parseLeaderboardEntry(raw: unknown): PublicLeaderboardEntry | null {
  if (!isPlainObject(raw)) return null;
  const handle = asString(raw.handle).trim();
  if (!handle) return null;
  const last = raw.last_receipt_seq ?? raw.lastReceiptSeq;
  let lastReceiptSeq: number | string | null = null;
  if (typeof last === "number" && Number.isFinite(last)) lastReceiptSeq = last;
  else if (typeof last === "string" && last.trim()) lastReceiptSeq = last;
  return {
    handle,
    payoutAddress: asString(raw.payout_address ?? raw.payoutAddress),
    verifiedProofs: asNumber(raw.verified_proofs ?? raw.verifiedProofs, 0),
    grossLiquidPoints: asNumber(raw.gross_liquid_points ?? raw.grossLiquidPoints, 0),
    protocolFeePoints: asNumber(raw.protocol_fee_points ?? raw.protocolFeePoints, 0),
    netContributorCredit: asNumber(raw.net_contributor_credit ?? raw.netContributorCredit, 0),
    lastReceiptSeq,
  };
}

async function readJson(resp: Response): Promise<Record<string, unknown>> {
  let body: unknown;
  try {
    body = await resp.json();
  } catch {
    throw new Error(`Hub returned non-JSON HTTP ${resp.status}`);
  }
  if (!isPlainObject(body)) {
    throw new Error(`Hub returned a non-object JSON payload (HTTP ${resp.status})`);
  }
  return body;
}

async function hubRequest(
  endpoint: string,
  path: string,
  init: RequestInit,
  fetchFn?: PublicFetchFn
): Promise<Record<string, unknown>> {
  const url = `${normalizeEndpoint(endpoint)}${path}`;
  const headers = new Headers(init.headers);
  if (!headers.has("content-type") && init.body != null) {
    headers.set("content-type", "application/json");
  }
  const resp = await (fetchFn ?? defaultFetch())(url, { ...init, headers });
  const body = await readJson(resp);
  if (!resp.ok || body.ok === false) {
    const err = asString(body.error, `HTTP ${resp.status}`);
    throw new Error(err);
  }
  return body;
}

function authHeaders(creds: PublicNodeCredentials): Record<string, string> {
  if (!creds.nodeId || !creds.nodeToken) {
    throw new Error("Public node credentials require nodeId and nodeToken");
  }
  if (looksLikeSecret(creds.nodeToken) && !creds.nodeToken.startsWith("lafto_")) {
    throw new Error("Refusing to send a node token that looks like a local LLM API key");
  }
  return {
    authorization: `Bearer ${creds.nodeToken}`,
    "content-type": "application/json",
  };
}

/**
 * Mirror of the hub anti-cheat gate in `sanitize_lean_submission`.
 * Rejects empty/short code, oversized payloads, and forbidden Lean tactics.
 */
export function validateCandidateLean(leanCode: string): LeanValidationResult {
  if (typeof leanCode !== "string" || leanCode.trim().length < MIN_LEAN_STRIPPED_CHARS) {
    return { ok: false, reason: "empty_or_too_short_lean_code" };
  }
  const bytes = new TextEncoder().encode(leanCode).length;
  if (bytes > MAX_LEAN_BYTES) {
    return { ok: false, reason: "lean_code_exceeds_256kib" };
  }
  for (const { re, reason } of FORBIDDEN_LEAN_PATTERNS) {
    if (re.test(leanCode)) {
      return { ok: false, reason };
    }
  }
  return { ok: true };
}

export async function registerPublicNode(
  endpoint: string,
  opts: {
    handle: string;
    payoutAddress?: string;
    llmProvider: string;
    capabilities?: string[];
  },
  fetchFn?: PublicFetchFn
): Promise<PublicNodeCredentials> {
  const handle = opts.handle.trim();
  const llmProvider = opts.llmProvider.trim();
  const payoutAddress = (opts.payoutAddress ?? "").trim();
  const capabilities = (opts.capabilities ?? ["byo-llm", "lean4-proof"]).map((c) => String(c));

  if (!handle) throw new Error("handle is required");
  if (!llmProvider) throw new Error("llmProvider is required");
  if (looksLikeSecret(handle) || looksLikeSecret(llmProvider) || looksLikeSecret(payoutAddress)) {
    throw new Error("Refusing to register with a field that looks like a local LLM API key");
  }
  for (const cap of capabilities) {
    if (looksLikeSecret(cap)) {
      throw new Error("Refusing to register with a capability that looks like a local LLM API key");
    }
  }

  const payload = {
    handle,
    payout_address: payoutAddress,
    llm_provider: llmProvider,
    capabilities,
  };
  assertNoLocalLlmSecrets(payload);

  const body = await hubRequest(
    endpoint,
    "/public/register",
    { method: "POST", body: JSON.stringify(payload) },
    fetchFn
  );

  const nodeId = asString(body.node_id);
  const nodeToken = asString(body.node_token);
  if (!nodeId || !nodeToken) {
    throw new Error("Registration response missing node_id or node_token");
  }

  return {
    nodeId,
    nodeToken,
    handle: asString(body.handle, handle),
    payoutAddress: asString(body.payout_address, payoutAddress) || undefined,
    economics: parseEconomics(body.economics),
  };
}

export async function leasePublicProblem(
  endpoint: string,
  creds: PublicNodeCredentials,
  ttlSec?: number,
  fetchFn?: PublicFetchFn
): Promise<PublicProblemLease> {
  const payload: Record<string, unknown> = { node_id: creds.nodeId };
  if (ttlSec != null) payload.ttl_sec = ttlSec;
  assertNoLocalLlmSecrets(payload);

  const body = await hubRequest(
    endpoint,
    "/public/lease",
    {
      method: "POST",
      headers: authHeaders(creds),
      body: JSON.stringify(payload),
    },
    fetchFn
  );

  const problem = isPlainObject(body.problem) ? body.problem : {};
  const problemId = asString(problem.id);
  if (!problemId) {
    throw new Error("Lease response missing problem.id");
  }

  return {
    nodeId: asString(body.node_id, creds.nodeId),
    handle: asString(body.handle, creds.handle),
    problemId,
    liquidPoints: asNumber(problem.liquid_points, 46),
    codeLines: asNumber(problem.code_lines, 0),
    commitDate: asString(problem.commit_date) || undefined,
    statementRawUrl: asString(body.statement_raw_url),
    expiresAt: asNumber(body.expires_at, 0),
    ttlSec: asNumber(body.ttl_sec, ttlSec ?? 900),
    economics: parseEconomics(body.economics),
  };
}

export async function submitPublicProof(
  endpoint: string,
  creds: PublicNodeCredentials,
  proof: { problemId: string; leanCode: string; llmModel: string },
  fetchFn?: PublicFetchFn
): Promise<PublicSubmissionReceipt> {
  const problemId = proof.problemId.trim();
  const leanCode = proof.leanCode;
  const llmModel = proof.llmModel.trim();

  if (!problemId) throw new Error("problemId is required");
  if (!llmModel) throw new Error("llmModel is required");
  if (looksLikeSecret(llmModel) || looksLikeSecret(problemId)) {
    throw new Error("Refusing to submit a field that looks like a local LLM API key");
  }

  const gate = validateCandidateLean(leanCode);
  if (!gate.ok) {
    throw new Error(gate.reason);
  }

  const payload = {
    node_id: creds.nodeId,
    problem_id: problemId,
    lean_code: leanCode,
    llm_model: llmModel,
  };
  assertNoLocalLlmSecrets(payload);

  const body = await hubRequest(
    endpoint,
    "/public/submit",
    {
      method: "POST",
      headers: authHeaders(creds),
      body: JSON.stringify(payload),
    },
    fetchFn
  );

  return {
    submissionId: asString(body.submission_id),
    problemId: asString(body.problem_id, problemId),
    proofSha256: asString(body.proof_sha256),
    status: asString(body.status, "queued_for_verify"),
    protocolFeeBps: asNumber(body.protocol_fee_bps, 0),
    estimatedLiquidPoints: asNumber(body.estimated_liquid_points, 0),
    ledgerIndex: asNumber(body.ledger_index, 0),
    entryHash: asString(body.entry_hash),
  };
}

export async function fetchPublicInfo(
  endpoint: string,
  fetchFn?: PublicFetchFn
): Promise<PublicInfo> {
  const body = await hubRequest(endpoint, "/public/info", { method: "GET" }, fetchFn);
  const top = Array.isArray(body.top_contributors) ? body.top_contributors : [];
  return {
    ok: Boolean(body.ok),
    protocol: asString(body.protocol, "leftafewthingsout-public-node-v1"),
    economics: parseEconomics(body.economics),
    publicNodesOnline: asNumber(body.public_nodes_online, 0),
    publicNodesRegistered: asNumber(body.public_nodes_registered, 0),
    publicQueueDepth: asNumber(body.public_queue_depth, 0),
    ledgerLength: asNumber(body.ledger_length, 0),
    ledgerHeadSha256: asString(body.ledger_head_sha256),
    topContributors: top
      .map(parseLeaderboardEntry)
      .filter((row): row is PublicLeaderboardEntry => row != null),
  };
}

export async function fetchPublicLeaderboard(
  endpoint: string,
  fetchFn?: PublicFetchFn
): Promise<PublicLeaderboardEntry[]> {
  const body = await hubRequest(endpoint, "/public/leaderboard", { method: "GET" }, fetchFn);
  const rows = Array.isArray(body.leaderboard) ? body.leaderboard : [];
  return rows
    .map(parseLeaderboardEntry)
    .filter((row): row is PublicLeaderboardEntry => row != null);
}
