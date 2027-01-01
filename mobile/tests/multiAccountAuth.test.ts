import assert from "node:assert/strict";
import test from "node:test";
import {
  base64UrlEncode,
  buildOAuthPkceSession,
  CONTRIBUTION_SCALES,
  MultiAccountPool,
  parseOAuthCallbackUrl,
  PROVIDER_CATALOG,
  sha256Bytes,
  type AccountProviderId,
  type ConnectedAccount,
} from "../src/auth/providerCatalog.ts";
import {
  buildProverUserPrompt,
  extractLeanCode,
  runLlmAttempt,
  type LlmConfig,
  type ProblemCandidate,
} from "../src/engines/llmContributor.ts";

const RFC7636_VERIFIER = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const RFC7636_CHALLENGE = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

const REQUIRED_PROVIDERS: AccountProviderId[] = [
  "antigravity",
  "google",
  "grok",
  "deepseek",
  "kimi",
  "muse",
  "anthropic",
  "openai",
  "openrouter",
];

const PROBLEM: ProblemCandidate = {
  id: "mo-compact-root",
  liquidPoints: 46,
  statement: "theorem main : True := by sorry",
  codeLines: 1,
};

const CLEAN_LEAN = "theorem main : True := by trivial";
const LEAN_FENCE = "```lean\n" + CLEAN_LEAN + "\n```";

type CapturedCall = { url: string; init?: RequestInit };

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function mockFetch(
  handler: (url: string, init?: RequestInit) => { body: unknown; status?: number }
): { fetchFn: typeof fetch; calls: CapturedCall[] } {
  const calls: CapturedCall[] = [];
  const fetchFn = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    calls.push({ url, init });
    const result = handler(url, init);
    return jsonResponse(result.body, result.status ?? 200);
  }) as typeof fetch;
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

function geminiOk(text: string, tokens = 18): unknown {
  return {
    candidates: [{ content: { parts: [{ text }] } }],
    usageMetadata: { totalTokenCount: tokens },
  };
}

function openaiOk(content: string, tokens = 22): unknown {
  return {
    choices: [{ message: { content } }],
    usage: { total_tokens: tokens },
  };
}

function makeAccount(
  overrides: Partial<ConnectedAccount> & Pick<ConnectedAccount, "accountId" | "providerId">
): ConnectedAccount {
  return {
    label: overrides.accountId,
    authMethod: "api_key",
    credential: "sk-test-account-key-1234",
    model: "test-model",
    baseUrl: "https://example.test/v1",
    enabled: true,
    cooldownUntilMs: 0,
    draftedCount: 0,
    verifiedCount: 0,
    tokensUsed: 0,
    ...overrides,
  };
}

test("PROVIDER_CATALOG covers antigravity, google, grok, deepseek, kimi, muse, anthropic, openai, and openrouter", () => {
  for (const id of REQUIRED_PROVIDERS) {
    const preset = PROVIDER_CATALOG[id];
    assert.ok(preset, `missing catalog entry for ${id}`);
    assert.equal(preset.id, id);
    assert.ok(preset.name.length > 0);
    assert.ok(preset.defaultBaseUrl.startsWith("https://"));
    assert.ok(preset.defaultModel.length > 0);
    assert.ok(preset.recommendedModels.length > 0);
    assert.ok(preset.supportedAuth.length > 0);
    assert.ok(preset.consoleKeyUrl.startsWith("https://"));
  }

  assert.equal(PROVIDER_CATALOG.antigravity.wireProtocol, "antigravity_bridge");
  assert.equal(PROVIDER_CATALOG.google.wireProtocol, "gemini");
  assert.equal(PROVIDER_CATALOG.google.defaultBaseUrl, "https://generativelanguage.googleapis.com/v1beta");
  assert.equal(PROVIDER_CATALOG.grok.defaultBaseUrl, "https://api.x.ai/v1");
  assert.equal(PROVIDER_CATALOG.deepseek.defaultBaseUrl, "https://api.deepseek.com/v1");
  assert.equal(PROVIDER_CATALOG.kimi.defaultBaseUrl, "https://api.moonshot.ai/v1");
  assert.equal(PROVIDER_CATALOG.muse.defaultBaseUrl, "https://api.muse.ai/v1");
  assert.equal(PROVIDER_CATALOG.anthropic.wireProtocol, "anthropic");
  assert.equal(PROVIDER_CATALOG.openai.defaultBaseUrl, "https://api.openai.com/v1");
  assert.equal(PROVIDER_CATALOG.openrouter.oauthAuthorizeUrl, "https://openrouter.ai/auth");
  assert.equal(PROVIDER_CATALOG.openrouter.defaultAuth, "oauth_pkce");

  const bigWay = CONTRIBUTION_SCALES.find((s) => s.id === "big_way");
  assert.ok(bigWay);
  assert.equal(bigWay.parallelLlmLanes, 6);
  assert.equal(bigWay.maxRepairAttempts, 4);
});

test("sha256Bytes + base64UrlEncode match the RFC 7636 Appendix B S256 vector", () => {
  const digest = sha256Bytes(RFC7636_VERIFIER);
  assert.equal(digest.length, 32);
  assert.equal(base64UrlEncode(digest), RFC7636_CHALLENGE);
  assert.equal(base64UrlEncode(digest).includes("+"), false);
  assert.equal(base64UrlEncode(digest).includes("/"), false);
  assert.equal(base64UrlEncode(digest).includes("="), false);
});

test("buildOAuthPkceSession produces the RFC 7636 S256 challenge and a valid OpenRouter authorize URL", () => {
  const session = buildOAuthPkceSession("openrouter", {
    fixedVerifier: RFC7636_VERIFIER,
    fixedState: "state-openrouter-1",
    redirectUri: "leftafewthingsout://oauth/callback",
  });

  assert.equal(session.providerId, "openrouter");
  assert.equal(session.codeVerifier, RFC7636_VERIFIER);
  assert.equal(session.codeChallenge, RFC7636_CHALLENGE);
  assert.equal(session.state, "state-openrouter-1");
  assert.equal(session.redirectUri, "leftafewthingsout://oauth/callback");

  const url = new URL(session.authorizeUrl);
  assert.equal(url.origin + url.pathname, "https://openrouter.ai/auth");
  assert.equal(url.searchParams.get("callback_url"), "leftafewthingsout://oauth/callback");
  assert.equal(url.searchParams.get("code_challenge"), RFC7636_CHALLENGE);
  assert.equal(url.searchParams.get("code_challenge_method"), "S256");
  assert.equal(url.searchParams.get("state"), "state-openrouter-1");
});

test("buildOAuthPkceSession produces a valid Google PKCE authorize URL", () => {
  const session = buildOAuthPkceSession("google", {
    clientId: "google-client-id.apps.googleusercontent.com",
    fixedVerifier: RFC7636_VERIFIER,
    fixedState: "state-google-1",
    redirectUri: "leftafewthingsout://oauth/callback",
  });

  assert.equal(session.codeChallenge, RFC7636_CHALLENGE);
  const url = new URL(session.authorizeUrl);
  assert.equal(url.origin + url.pathname, "https://accounts.google.com/o/oauth2/v2/auth");
  assert.equal(url.searchParams.get("response_type"), "code");
  assert.equal(url.searchParams.get("client_id"), "google-client-id.apps.googleusercontent.com");
  assert.equal(url.searchParams.get("redirect_uri"), "leftafewthingsout://oauth/callback");
  assert.equal(url.searchParams.get("code_challenge"), RFC7636_CHALLENGE);
  assert.equal(url.searchParams.get("code_challenge_method"), "S256");
  assert.equal(url.searchParams.get("state"), "state-google-1");
  assert.match(url.searchParams.get("scope") || "", /generative-language/);
});

test("parseOAuthCallbackUrl extracts code when state matches", () => {
  const parsed = parseOAuthCallbackUrl(
    "leftafewthingsout://oauth/callback?code=auth-code-42&state=expected-state",
    "expected-state"
  );
  assert.equal(parsed.ok, true);
  if (!parsed.ok) return;
  assert.equal(parsed.code, "auth-code-42");
  assert.equal(parsed.accessToken, undefined);
});

test("parseOAuthCallbackUrl extracts access_token from query and hash", () => {
  const query = parseOAuthCallbackUrl(
    "leftafewthingsout://oauth/callback?access_token=ya29.token-from-query&state=s1",
    "s1"
  );
  assert.equal(query.ok, true);
  if (query.ok) assert.equal(query.accessToken, "ya29.token-from-query");

  const hash = parseOAuthCallbackUrl(
    "leftafewthingsout://oauth/callback?state=s2#access_token=ya29.token-from-hash",
    "s2"
  );
  assert.equal(hash.ok, true);
  if (hash.ok) assert.equal(hash.accessToken, "ya29.token-from-hash");
});

test("parseOAuthCallbackUrl rejects mismatched state and malformed callbacks", () => {
  const mismatch = parseOAuthCallbackUrl(
    "leftafewthingsout://oauth/callback?code=auth-code-42&state=attacker-state",
    "expected-state"
  );
  assert.equal(mismatch.ok, false);
  if (!mismatch.ok) assert.match(mismatch.error, /state mismatch/i);

  const missing = parseOAuthCallbackUrl(
    "leftafewthingsout://oauth/callback?state=expected-state",
    "expected-state"
  );
  assert.equal(missing.ok, false);

  const malformed = parseOAuthCallbackUrl("not a url", "expected-state");
  assert.equal(malformed.ok, false);
  if (!malformed.ok) assert.match(malformed.error, /Malformed/i);

  const providerError = parseOAuthCallbackUrl(
    "leftafewthingsout://oauth/callback?error=access_denied&state=expected-state",
    "expected-state"
  );
  assert.equal(providerError.ok, false);
  if (!providerError.ok) assert.match(providerError.error, /access_denied/);
});

test("MultiAccountPool round-robins across multiple enabled accounts", () => {
  const pool = new MultiAccountPool([
    makeAccount({ accountId: "acc-a", providerId: "google" }),
    makeAccount({ accountId: "acc-b", providerId: "grok" }),
    makeAccount({ accountId: "acc-c", providerId: "deepseek" }),
  ]);

  const now = 1_700_000_000_000;
  assert.equal(pool.activeCount(now), 3);
  assert.equal(pool.acquireNext(now)?.accountId, "acc-a");
  assert.equal(pool.acquireNext(now)?.accountId, "acc-b");
  assert.equal(pool.acquireNext(now)?.accountId, "acc-c");
  assert.equal(pool.acquireNext(now)?.accountId, "acc-a");
  assert.equal(pool.acquireNext(now)?.accountId, "acc-b");
});

test("MultiAccountPool skips 429 rate-limited cooling-down accounts", () => {
  const pool = new MultiAccountPool([
    makeAccount({ accountId: "acc-a", providerId: "google" }),
    makeAccount({ accountId: "acc-b", providerId: "kimi" }),
    makeAccount({ accountId: "acc-c", providerId: "muse" }),
  ]);

  const now = 1_700_000_000_000;
  assert.equal(pool.acquireNext(now)?.accountId, "acc-a");
  pool.markRateLimited("acc-b", 45_000, now);
  assert.equal(pool.activeCount(now), 2);
  assert.equal(pool.acquireNext(now)?.accountId, "acc-c");
  assert.equal(pool.acquireNext(now)?.accountId, "acc-a");
  assert.equal(pool.acquireNext(now)?.accountId, "acc-c");

  const afterCooldown = now + 45_000;
  assert.equal(pool.activeCount(afterCooldown), 3);
  const recovered = [
    pool.acquireNext(afterCooldown)?.accountId,
    pool.acquireNext(afterCooldown)?.accountId,
    pool.acquireNext(afterCooldown)?.accountId,
  ];
  assert.deepEqual(new Set(recovered), new Set(["acc-a", "acc-b", "acc-c"]));
});

test("runLlmAttempt sends Authorization Bearer for Google OAuth ya29 tokens", async () => {
  const { fetchFn, calls } = mockFetch(() => ({ body: geminiOk(LEAN_FENCE) }));
  const cfg: LlmConfig = {
    provider: "google",
    apiKey: "ya29.google-oauth-access-token",
    model: "gemini-2.5-pro",
    authMethod: "oauth_pkce",
  };

  const result = await runLlmAttempt(cfg, PROBLEM, { fetchFn });
  assert.equal(result.status, "drafted");
  assert.equal(result.leanProof, CLEAN_LEAN);
  assert.equal(calls.length, 1);
  assert.equal(
    calls[0].url,
    "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent"
  );
  assert.equal(calls[0].url.includes("key="), false);
  assert.equal(headerValue(calls[0].init, "authorization"), "Bearer ya29.google-oauth-access-token");
});

test("runLlmAttempt sends Gemini AI Studio API keys as ?key= query params", async () => {
  const { fetchFn, calls } = mockFetch(() => ({ body: geminiOk(LEAN_FENCE) }));
  const cfg: LlmConfig = {
    provider: "google",
    apiKey: "AIzaSyGeminiStudioKeyExample",
    model: "gemini-2.5-flash",
    authMethod: "api_key",
  };

  const result = await runLlmAttempt(cfg, PROBLEM, { fetchFn });
  assert.equal(result.status, "drafted");
  assert.equal(calls.length, 1);
  const url = new URL(calls[0].url);
  assert.equal(
    url.origin + url.pathname,
    "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent"
  );
  assert.equal(url.searchParams.get("key"), "AIzaSyGeminiStudioKeyExample");
  assert.equal(headerValue(calls[0].init, "authorization"), "");
});

test("runLlmAttempt strips <think> blocks from DeepSeek and Kimi outputs", async () => {
  const thinkWrapped =
    "<think>\n```lean\ntheorem main : True := by sorry\n```\ninternal chain of thought\n</think>\n" +
    LEAN_FENCE;

  assert.equal(extractLeanCode(thinkWrapped), CLEAN_LEAN);

  const deepseek = mockFetch(() => ({ body: openaiOk(thinkWrapped) }));
  const dsResult = await runLlmAttempt(
    {
      provider: "deepseek",
      apiKey: "sk-deepseek-test-key",
      model: "deepseek-reasoner",
    },
    PROBLEM,
    { fetchFn: deepseek.fetchFn }
  );
  assert.equal(dsResult.status, "drafted");
  assert.equal(dsResult.leanProof, CLEAN_LEAN);
  assert.equal(deepseek.calls[0].url, "https://api.deepseek.com/v1/chat/completions");

  const kimi = mockFetch(() => ({ body: openaiOk(thinkWrapped) }));
  const kimiResult = await runLlmAttempt(
    {
      provider: "kimi",
      apiKey: "sk-kimi-test-key",
      model: "kimi-k2-thinking",
    },
    PROBLEM,
    { fetchFn: kimi.fetchFn }
  );
  assert.equal(kimiResult.status, "drafted");
  assert.equal(kimiResult.leanProof, CLEAN_LEAN);
  assert.equal(kimi.calls[0].url, "https://api.moonshot.ai/v1/chat/completions");
});

test("runLlmAttempt routes Grok to api.x.ai, Kimi to api.moonshot.ai, and Muse to api.muse.ai", async () => {
  const grok = mockFetch(() => ({ body: openaiOk(LEAN_FENCE) }));
  const grokResult = await runLlmAttempt(
    { provider: "grok", apiKey: "xai-test-key", model: "grok-4" },
    PROBLEM,
    { fetchFn: grok.fetchFn }
  );
  assert.equal(grokResult.status, "drafted");
  assert.equal(grok.calls[0].url, "https://api.x.ai/v1/chat/completions");
  assert.equal(headerValue(grok.calls[0].init, "authorization"), "Bearer xai-test-key");
  assert.equal(bodyJson(grok.calls[0].init).model, "grok-4");

  const kimi = mockFetch(() => ({ body: openaiOk(LEAN_FENCE) }));
  await runLlmAttempt(
    { provider: "kimi", apiKey: "moonshot-test-key", model: "kimi-k2-thinking" },
    PROBLEM,
    { fetchFn: kimi.fetchFn }
  );
  assert.equal(kimi.calls[0].url, "https://api.moonshot.ai/v1/chat/completions");
  assert.equal(headerValue(kimi.calls[0].init, "authorization"), "Bearer moonshot-test-key");

  const muse = mockFetch(() => ({ body: openaiOk(LEAN_FENCE) }));
  await runLlmAttempt(
    { provider: "muse", apiKey: "muse-test-key", model: "muse-math-reasoner" },
    PROBLEM,
    { fetchFn: muse.fetchFn }
  );
  assert.equal(muse.calls[0].url, "https://api.muse.ai/v1/chat/completions");
  assert.equal(headerValue(muse.calls[0].init, "authorization"), "Bearer muse-test-key");
  assert.equal(bodyJson(muse.calls[0].init).model, "muse-math-reasoner");
});

test("runLlmAttempt maps HTTP 429 to status rate_limited", async () => {
  const gemini = mockFetch(() => ({ body: { error: { message: "quota" } }, status: 429 }));
  const geminiResult = await runLlmAttempt(
    {
      provider: "google",
      apiKey: "AIzaSyGeminiStudioKeyExample",
      model: "gemini-2.5-pro",
      authMethod: "api_key",
    },
    PROBLEM,
    { fetchFn: gemini.fetchFn }
  );
  assert.equal(geminiResult.status, "rate_limited");
  assert.equal(geminiResult.tokensUsed, 0);
  assert.match(geminiResult.summary, /429/);

  const grok = mockFetch(() => ({ body: { error: { message: "rate" } }, status: 429 }));
  const grokResult = await runLlmAttempt(
    { provider: "grok", apiKey: "xai-test-key", model: "grok-4" },
    PROBLEM,
    { fetchFn: grok.fetchFn }
  );
  assert.equal(grokResult.status, "rate_limited");
  assert.match(grokResult.summary, /rotating to next account/);
});

test("runLlmAttempt includes Lean compiler feedback in repair prompts", async () => {
  const compilerFeedback =
    "error: unknown identifier 'Nat.succ_eq_add_one'\n  at theorem main line 4";
  const previousLeanCode = "theorem main : True := by\n  exact Nat.succ_eq_add_one";

  const prompt = buildProverUserPrompt(PROBLEM, {
    attemptNumber: 2,
    previousLeanCode,
    compilerFeedback,
  });
  assert.match(prompt, /Lean 4\.33\.1 Repair Attempt 2/);
  assert.match(prompt, /Exact Lean 4\.33\.1 Compiler Error Output/);
  assert.ok(prompt.includes(compilerFeedback));
  assert.ok(prompt.includes(previousLeanCode));

  const { fetchFn, calls } = mockFetch(() => ({ body: openaiOk(LEAN_FENCE) }));
  const result = await runLlmAttempt(
    { provider: "deepseek", apiKey: "sk-deepseek-test-key", model: "deepseek-reasoner" },
    PROBLEM,
    {
      fetchFn,
      repair: {
        attemptNumber: 2,
        previousLeanCode,
        compilerFeedback,
      },
    }
  );

  assert.equal(result.status, "drafted");
  assert.equal(calls.length, 1);
  const payload = bodyJson(calls[0].init);
  const messages = payload.messages as Array<{ role: string; content: string }>;
  const user = messages.find((m) => m.role === "user");
  assert.ok(user);
  assert.ok(user.content.includes(compilerFeedback));
  assert.ok(user.content.includes(previousLeanCode));
  assert.match(user.content, /Repair Attempt 2/);
});
