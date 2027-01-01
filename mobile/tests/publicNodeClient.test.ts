import assert from "node:assert/strict";
import test from "node:test";
import {
  fetchPublicInfo,
  fetchPublicLeaderboard,
  leasePublicProblem,
  registerPublicNode,
  submitPublicProof,
  validateCandidateLean,
  type PublicFetchFn,
  type PublicNodeCredentials,
} from "../src/swarm/publicNodeClient.ts";

const ENDPOINT = "http://127.0.0.1:7420";

const ECONOMICS = {
  epoch: "genesis-v1",
  current_fee_bps: 0,
  planned_steady_fee_bps: 500,
  fee_denomination: "liquid_points_credit",
  settlement_model: "sha256-hash-chained-proof-of-useful-math",
  coordinator_handle: "@faddat",
};

const CREDS: PublicNodeCredentials = {
  nodeId: "pub_abc123",
  nodeToken: "lafto_deadbeefcafebabe",
  handle: "mobile_tester",
};

const CLEAN_LEAN = `import Mathlib
theorem main : True := by
  trivial
`;

type CapturedCall = { url: string; init?: RequestInit };

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function mockFetch(
  handler: (url: string, init?: RequestInit) => unknown,
  status = 200
): { fetchFn: PublicFetchFn; calls: CapturedCall[] } {
  const calls: CapturedCall[] = [];
  const fetchFn: PublicFetchFn = async (url, init) => {
    calls.push({ url, init });
    return jsonResponse(handler(url, init), status);
  };
  return { fetchFn, calls };
}

function headerValue(init: RequestInit | undefined, name: string): string {
  const headers = init?.headers;
  if (!headers) return "";
  if (headers instanceof Headers) return headers.get(name) ?? "";
  if (Array.isArray(headers)) {
    const hit = headers.find(([k]) => k.toLowerCase() === name.toLowerCase());
    return hit ? hit[1] : "";
  }
  const rec = headers as Record<string, string>;
  const key = Object.keys(rec).find((k) => k.toLowerCase() === name.toLowerCase());
  return key ? rec[key] : "";
}

function bodyJson(init: RequestInit | undefined): Record<string, unknown> {
  return JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
}

test("registerPublicNode posts handle, payout, and llm provider without API keys", async () => {
  const { fetchFn, calls } = mockFetch(() => ({
    ok: true,
    node_id: "pub_abc123",
    node_token: "lafto_deadbeefcafebabe",
    handle: "mobile_tester",
    payout_address: "ed25519:wallet",
    economics: ECONOMICS,
  }));

  const creds = await registerPublicNode(
    ENDPOINT + "/",
    {
      handle: "mobile_tester",
      payoutAddress: "ed25519:wallet",
      llmProvider: "byo-gemini",
      capabilities: ["byo-llm", "lean4-proof"],
    },
    fetchFn
  );

  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, `${ENDPOINT}/public/register`);
  assert.equal(calls[0].init?.method, "POST");
  const payload = bodyJson(calls[0].init);
  assert.deepEqual(payload, {
    handle: "mobile_tester",
    payout_address: "ed25519:wallet",
    llm_provider: "byo-gemini",
    capabilities: ["byo-llm", "lean4-proof"],
  });
  assert.equal("apiKey" in payload, false);
  assert.equal("api_key" in payload, false);
  assert.equal(JSON.stringify(payload).includes("GEMINI_API_KEY"), false);
  assert.equal(creds.nodeId, "pub_abc123");
  assert.equal(creds.nodeToken, "lafto_deadbeefcafebabe");
  assert.equal(creds.handle, "mobile_tester");
  assert.equal(creds.economics?.currentFeeBps, 0);
  assert.equal(creds.economics?.plannedSteadyFeeBps, 500);
});

test("registerPublicNode rejects a handle that looks like a local LLM API key", async () => {
  const { fetchFn, calls } = mockFetch(() => ({ ok: true }));
  await assert.rejects(
    () =>
      registerPublicNode(
        ENDPOINT,
        { handle: "sk-abcdefghijklmnopqrstuvwxyz123456", llmProvider: "byo-openai" },
        fetchFn
      ),
    /API key/
  );
  assert.equal(calls.length, 0);
});

test("leasePublicProblem sends Authorization Bearer and node_id", async () => {
  const { fetchFn, calls } = mockFetch(() => ({
    ok: true,
    node_id: CREDS.nodeId,
    handle: CREDS.handle,
    problem: {
      id: "mo-compact-root",
      liquid_points: 46,
      code_lines: 12,
      commit_date: "2026-12-01",
    },
    statement_raw_url:
      "https://raw.githubusercontent.com/lefttosolve2/open-math-agents/main/statements/mo-compact-root.lean",
    expires_at: 1_800_000_000,
    ttl_sec: 900,
    economics: ECONOMICS,
  }));

  const lease = await leasePublicProblem(ENDPOINT, CREDS, 900, fetchFn);

  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, `${ENDPOINT}/public/lease`);
  assert.equal(headerValue(calls[0].init, "authorization"), `Bearer ${CREDS.nodeToken}`);
  const payload = bodyJson(calls[0].init);
  assert.equal(payload.node_id, CREDS.nodeId);
  assert.equal(payload.ttl_sec, 900);
  assert.equal("node_token" in payload, false);
  assert.equal(lease.problemId, "mo-compact-root");
  assert.equal(lease.liquidPoints, 46);
  assert.equal(lease.ttlSec, 900);
  assert.equal(lease.economics.epoch, "genesis-v1");
});

test("validateCandidateLean accepts a clean proof and rejects empty or short code", () => {
  assert.deepEqual(validateCandidateLean(CLEAN_LEAN), { ok: true });
  assert.deepEqual(validateCandidateLean(""), { ok: false, reason: "empty_or_too_short_lean_code" });
  assert.deepEqual(validateCandidateLean("   \n  "), {
    ok: false,
    reason: "empty_or_too_short_lean_code",
  });
  assert.deepEqual(validateCandidateLean("short"), {
    ok: false,
    reason: "empty_or_too_short_lean_code",
  });
});

test("validateCandidateLean rejects sorry, admit, and native_decide", () => {
  const sorry = validateCandidateLean("theorem main : True := by sorry\n-- padding text");
  assert.equal(sorry.ok, false);
  if (!sorry.ok) assert.equal(sorry.reason, "forbidden_sorry");

  const admit = validateCandidateLean("theorem main : True := by admit\n-- padding text");
  assert.equal(admit.ok, false);
  if (!admit.ok) assert.equal(admit.reason, "forbidden_admit");

  const native = validateCandidateLean("theorem main : True := by native_decide\n-- pad");
  assert.equal(native.ok, false);
  if (!native.ok) assert.equal(native.reason, "forbidden_native_decide");
});

test("validateCandidateLean rejects axiom declarations and #eval", () => {
  const axiom = validateCandidateLean("axiom cheat : False\ntheorem main : True := by trivial\n");
  assert.equal(axiom.ok, false);
  if (!axiom.ok) assert.equal(axiom.reason, "forbidden_axiom");

  const evalGate = validateCandidateLean("#eval 1 + 1\ntheorem main : True := by trivial\n");
  assert.equal(evalGate.ok, false);
  if (!evalGate.ok) assert.equal(evalGate.reason, "forbidden_eval");
});

test("submitPublicProof posts lean code with Bearer auth and returns a receipt", async () => {
  const { fetchFn, calls } = mockFetch(() => ({
    ok: true,
    submission_id: "sub_feedface",
    problem_id: "mo-compact-root",
    proof_sha256: "abc123",
    status: "queued_for_verify",
    protocol_fee_bps: 0,
    estimated_liquid_points: 46,
    ledger_index: 3,
    entry_hash: "deadbeef",
  }));

  const receipt = await submitPublicProof(
    ENDPOINT,
    CREDS,
    { problemId: "mo-compact-root", leanCode: CLEAN_LEAN, llmModel: "gemini-2.5-pro" },
    fetchFn
  );

  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, `${ENDPOINT}/public/submit`);
  assert.equal(headerValue(calls[0].init, "authorization"), `Bearer ${CREDS.nodeToken}`);
  const payload = bodyJson(calls[0].init);
  assert.equal(payload.node_id, CREDS.nodeId);
  assert.equal(payload.problem_id, "mo-compact-root");
  assert.equal(payload.lean_code, CLEAN_LEAN);
  assert.equal(payload.llm_model, "gemini-2.5-pro");
  assert.equal("apiKey" in payload, false);
  assert.equal(receipt.submissionId, "sub_feedface");
  assert.equal(receipt.status, "queued_for_verify");
  assert.equal(receipt.estimatedLiquidPoints, 46);
  assert.equal(receipt.entryHash, "deadbeef");
});

test("submitPublicProof refuses sorry locally and never calls the hub", async () => {
  const { fetchFn, calls } = mockFetch(() => ({ ok: true }));
  await assert.rejects(
    () =>
      submitPublicProof(
        ENDPOINT,
        CREDS,
        {
          problemId: "mo-compact-root",
          leanCode: "theorem main : True := by sorry\n-- padding text",
          llmModel: "gemini-2.5-pro",
        },
        fetchFn
      ),
    /forbidden_sorry/
  );
  assert.equal(calls.length, 0);
});

test("fetchPublicLeaderboard parses ranked contributor credit rows", async () => {
  const { fetchFn, calls } = mockFetch(() => ({
    ok: true,
    economics: ECONOMICS,
    ledger_length: 4,
    ledger_head_sha256: "aa".repeat(32),
    leaderboard: [
      {
        handle: "alice",
        payout_address: "ed25519:alice",
        verified_proofs: 2,
        gross_liquid_points: 92,
        protocol_fee_points: 0,
        net_contributor_credit: 92,
        last_receipt_seq: 17,
      },
      {
        handle: "bob",
        payout_address: "",
        verified_proofs: 1,
        gross_liquid_points: 46,
        protocol_fee_points: 0,
        net_contributor_credit: 46,
        last_receipt_seq: null,
      },
      { verified_proofs: 9 },
    ],
  }));

  const rows = await fetchPublicLeaderboard(ENDPOINT, fetchFn);
  assert.equal(calls[0].url, `${ENDPOINT}/public/leaderboard`);
  assert.equal(calls[0].init?.method, "GET");
  assert.equal(rows.length, 2);
  assert.deepEqual(rows[0], {
    handle: "alice",
    payoutAddress: "ed25519:alice",
    verifiedProofs: 2,
    grossLiquidPoints: 92,
    protocolFeePoints: 0,
    netContributorCredit: 92,
    lastReceiptSeq: 17,
  });
  assert.equal(rows[1].handle, "bob");
  assert.equal(rows[1].netContributorCredit, 46);
  assert.equal(rows[1].lastReceiptSeq, null);
});

test("fetchPublicInfo parses economics, queue depth, and top contributors", async () => {
  const { fetchFn, calls } = mockFetch(() => ({
    ok: true,
    protocol: "leftafewthingsout-public-node-v1",
    economics: ECONOMICS,
    public_nodes_online: 3,
    public_nodes_registered: 8,
    public_queue_depth: 12,
    ledger_length: 20,
    ledger_head_sha256: "bb".repeat(32),
    top_contributors: [
      {
        handle: "alice",
        payout_address: "ed25519:alice",
        verified_proofs: 2,
        gross_liquid_points: 92,
        protocol_fee_points: 0,
        net_contributor_credit: 92,
        last_receipt_seq: 17,
      },
    ],
  }));

  const info = await fetchPublicInfo(ENDPOINT, fetchFn);
  assert.equal(calls[0].url, `${ENDPOINT}/public/info`);
  assert.equal(info.ok, true);
  assert.equal(info.publicQueueDepth, 12);
  assert.equal(info.economics.currentFeeBps, 0);
  assert.equal(info.economics.coordinatorHandle, "@faddat");
  assert.equal(info.topContributors[0]?.handle, "alice");
});
