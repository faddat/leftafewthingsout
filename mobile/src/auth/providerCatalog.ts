/**
 * First-Class Multi-Account Provider Catalog, OAuth PKCE & Multi-Account Pool
 * Supports signing in / connecting accounts across:
 *   - Antigravity (Google Antigravity OAuth / Companion Gateway / Session Token -> Neon, Hydrogen, Carbon)
 *   - Google (Google OAuth 2.0 PKCE Bearer token or Gemini AI Studio API Key)
 *   - Grok (xAI Account OAuth / xAI API -> grok-4 / grok-3-mini)
 *   - DeepSeek (DeepSeek API -> deepseek-reasoner R1 / deepseek-chat V3)
 *   - Kimi (Moonshot Kimi Account / API -> kimi-k2-thinking / moonshot-v1-128k)
 *   - Muse (Muse Account OAuth / Muse API -> muse-math-reasoner / muse-pro)
 *   - Anthropic Claude, OpenAI, and OpenRouter (1-click PKCE OAuth!)
 *
 * Security invariant: All OAuth tokens and API keys stay 100% on-device and are
 * NEVER sent to the LeftAFewThingsOut swarm hub.
 */

export type AccountProviderId =
  | "antigravity"
  | "google"
  | "grok"
  | "deepseek"
  | "kimi"
  | "muse"
  | "anthropic"
  | "openai"
  | "openrouter";

export type AuthMethod = "oauth_pkce" | "companion_session" | "api_key";

export type WireProtocol =
  | "gemini"
  | "anthropic"
  | "openai_compat"
  | "antigravity_bridge";

export interface ProviderPreset {
  id: AccountProviderId;
  name: string;
  badge: string;
  tagline: string;
  wireProtocol: WireProtocol;
  supportedAuth: AuthMethod[];
  defaultAuth: AuthMethod;
  defaultBaseUrl: string;
  defaultModel: string;
  recommendedModels: string[];
  oauthAuthorizeUrl?: string;
  oauthTokenUrl?: string;
  oauthScopes?: string[];
  consoleKeyUrl: string;
}

export interface ConnectedAccount {
  accountId: string;
  providerId: AccountProviderId;
  label: string;
  authMethod: AuthMethod;
  /** Either an OAuth Bearer access_token, Antigravity session token, or API key (on-device ONLY). */
  credential: string;
  model: string;
  baseUrl: string;
  enabled: boolean;
  /** Epoch ms until which this account is cooling down after a 429 / quota error. */
  cooldownUntilMs: number;
  draftedCount: number;
  verifiedCount: number;
  tokensUsed: number;
}

export interface ContributionScalePreset {
  id: "eco" | "turbo" | "big_way";
  label: string;
  parallelLlmLanes: number;
  maxRepairAttempts: number;
  gpuBatchSize: number;
  thermalCapPct: number;
  description: string;
}

export const CONTRIBUTION_SCALES: ContributionScalePreset[] = [
  {
    id: "eco",
    label: "Eco (1x)",
    parallelLlmLanes: 1,
    maxRepairAttempts: 2,
    gpuBatchSize: 16_384,
    thermalCapPct: 40,
    description: "1 prover lane + cool background GPU/CPU",
  },
  {
    id: "turbo",
    label: "Turbo (3x)",
    parallelLlmLanes: 3,
    maxRepairAttempts: 3,
    gpuBatchSize: 65_536,
    thermalCapPct: 70,
    description: "3 parallel prover lanes across your accounts + fast Metal/GLES GPU",
  },
  {
    id: "big_way",
    label: "BIG WAY (6x Max)",
    parallelLlmLanes: 6,
    maxRepairAttempts: 4,
    gpuBatchSize: 131_072,
    thermalCapPct: 85,
    description: "6 parallel multi-account prover lanes + 4-shot Lean repair + full GPU/CPU",
  },
];

export const PROVIDER_CATALOG: Record<AccountProviderId, ProviderPreset> = {
  antigravity: {
    id: "antigravity",
    name: "Antigravity",
    badge: "AGY",
    tagline: "Sign in with Google Antigravity (Neon / Hydrogen / Carbon)",
    wireProtocol: "antigravity_bridge",
    supportedAuth: ["oauth_pkce", "companion_session", "api_key"],
    defaultAuth: "oauth_pkce",
    defaultBaseUrl: "https://antigravity.google/api/v1",
    defaultModel: "gemini-neon-medium",
    recommendedModels: ["gemini-neon-medium", "gemini-hydrogen-medium", "gemini-carbon-medium"],
    oauthAuthorizeUrl: "https://accounts.google.com/o/oauth2/v2/auth",
    oauthTokenUrl: "https://oauth2.googleapis.com/token",
    oauthScopes: ["openid", "email", "https://www.googleapis.com/auth/generative-language.retriever"],
    consoleKeyUrl: "https://antigravity.google",
  },
  google: {
    id: "google",
    name: "Google / Gemini",
    badge: "G",
    tagline: "Google Account Sign-In (OAuth) or Gemini AI Studio Key",
    wireProtocol: "gemini",
    supportedAuth: ["oauth_pkce", "api_key"],
    defaultAuth: "oauth_pkce",
    defaultBaseUrl: "https://generativelanguage.googleapis.com/v1beta",
    defaultModel: "gemini-2.5-pro",
    recommendedModels: ["gemini-2.5-pro", "gemini-2.5-flash"],
    oauthAuthorizeUrl: "https://accounts.google.com/o/oauth2/v2/auth",
    oauthTokenUrl: "https://oauth2.googleapis.com/token",
    oauthScopes: ["openid", "email", "https://www.googleapis.com/auth/generative-language"],
    consoleKeyUrl: "https://aistudio.google.com/apikey",
  },
  grok: {
    id: "grok",
    name: "Grok (xAI)",
    badge: "X",
    tagline: "Sign in with Grok / xAI Account or xAI API Key",
    wireProtocol: "openai_compat",
    supportedAuth: ["oauth_pkce", "api_key"],
    defaultAuth: "oauth_pkce",
    defaultBaseUrl: "https://api.x.ai/v1",
    defaultModel: "grok-4",
    recommendedModels: ["grok-4", "grok-3-mini"],
    oauthAuthorizeUrl: "https://accounts.x.ai/oauth2/authorize",
    oauthTokenUrl: "https://accounts.x.ai/oauth2/token",
    oauthScopes: ["inference:write", "profile"],
    consoleKeyUrl: "https://console.x.ai",
  },
  deepseek: {
    id: "deepseek",
    name: "DeepSeek",
    badge: "DS",
    tagline: "DeepSeek R1 Reasoner & V3 API",
    wireProtocol: "openai_compat",
    supportedAuth: ["api_key"],
    defaultAuth: "api_key",
    defaultBaseUrl: "https://api.deepseek.com/v1",
    defaultModel: "deepseek-reasoner",
    recommendedModels: ["deepseek-reasoner", "deepseek-chat"],
    consoleKeyUrl: "https://platform.deepseek.com/api_keys",
  },
  kimi: {
    id: "kimi",
    name: "Kimi (Moonshot)",
    badge: "K",
    tagline: "Sign in with Kimi / Moonshot Account or API Key",
    wireProtocol: "openai_compat",
    supportedAuth: ["oauth_pkce", "api_key"],
    defaultAuth: "api_key",
    defaultBaseUrl: "https://api.moonshot.ai/v1",
    defaultModel: "kimi-k2-thinking",
    recommendedModels: ["kimi-k2-thinking", "kimi-k2.5", "moonshot-v1-128k"],
    oauthAuthorizeUrl: "https://platform.moonshot.ai/oauth/authorize",
    consoleKeyUrl: "https://platform.moonshot.ai/console/api-keys",
  },
  muse: {
    id: "muse",
    name: "Muse",
    badge: "M",
    tagline: "Sign in with Muse Account or Muse API Token",
    wireProtocol: "openai_compat",
    supportedAuth: ["oauth_pkce", "api_key"],
    defaultAuth: "oauth_pkce",
    defaultBaseUrl: "https://api.muse.ai/v1",
    defaultModel: "muse-math-reasoner",
    recommendedModels: ["muse-math-reasoner", "muse-pro"],
    oauthAuthorizeUrl: "https://muse.ai/oauth/authorize",
    oauthTokenUrl: "https://api.muse.ai/oauth/token",
    oauthScopes: ["inference"],
    consoleKeyUrl: "https://muse.ai/settings/api",
  },
  anthropic: {
    id: "anthropic",
    name: "Claude",
    badge: "C",
    tagline: "Anthropic Claude Sonnet / Opus API",
    wireProtocol: "anthropic",
    supportedAuth: ["api_key"],
    defaultAuth: "api_key",
    defaultBaseUrl: "https://api.anthropic.com/v1",
    defaultModel: "claude-sonnet-4-6",
    recommendedModels: ["claude-sonnet-4-6", "claude-opus-4-6"],
    consoleKeyUrl: "https://console.anthropic.com/settings/keys",
  },
  openai: {
    id: "openai",
    name: "OpenAI",
    badge: "OA",
    tagline: "OpenAI o3 / GPT-4.1 API",
    wireProtocol: "openai_compat",
    supportedAuth: ["api_key"],
    defaultAuth: "api_key",
    defaultBaseUrl: "https://api.openai.com/v1",
    defaultModel: "o3",
    recommendedModels: ["o3", "gpt-4.1"],
    consoleKeyUrl: "https://platform.openai.com/api-keys",
  },
  openrouter: {
    id: "openrouter",
    name: "OpenRouter (1-Tap OAuth)",
    badge: "OR",
    tagline: "1-Tap PKCE Sign-In -> DeepSeek, Kimi, Grok, Gemini & Qwen",
    wireProtocol: "openai_compat",
    supportedAuth: ["oauth_pkce", "api_key"],
    defaultAuth: "oauth_pkce",
    defaultBaseUrl: "https://openrouter.ai/api/v1",
    defaultModel: "deepseek/deepseek-r1",
    recommendedModels: [
      "deepseek/deepseek-r1",
      "moonshotai/kimi-k2",
      "x-ai/grok-4",
      "google/gemini-2.5-pro",
      "qwen/qwq-32b",
    ],
    oauthAuthorizeUrl: "https://openrouter.ai/auth",
    oauthTokenUrl: "https://openrouter.ai/api/v1/auth/keys",
    consoleKeyUrl: "https://openrouter.ai/settings/keys",
  },
};

export const PROVIDER_LIST: ProviderPreset[] = Object.values(PROVIDER_CATALOG);

// ── RFC 7636 PKCE (Pure JS SHA-256 + Base64URL so Hermes & Node both work!) ──

const K256 = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);

function rotr(x: number, n: number): number {
  return (x >>> n) | (x << (32 - n));
}

export function sha256Bytes(ascii: string): Uint8Array {
  const msg = new Uint8Array(ascii.length);
  for (let i = 0; i < ascii.length; i++) msg[i] = ascii.charCodeAt(i) & 0xff;
  const bitLen = msg.length * 8;
  const padLen = ((msg.length + 9 + 63) & ~63);
  const buf = new Uint8Array(padLen);
  buf.set(msg);
  buf[msg.length] = 0x80;
  const dv = new DataView(buf.buffer);
  dv.setUint32(padLen - 4, bitLen >>> 0, false);
  dv.setUint32(padLen - 8, Math.floor(bitLen / 0x100000000), false);

  let h0 = 0x6a09e667, h1 = 0xbb67ae85, h2 = 0x3c6ef372, h3 = 0xa54ff53a;
  let h4 = 0x510e527f, h5 = 0x9b05688c, h6 = 0x1f83d9ab, h7 = 0x5be0cd19;
  const w = new Uint32Array(64);

  for (let off = 0; off < padLen; off += 64) {
    for (let i = 0; i < 16; i++) w[i] = dv.getUint32(off + i * 4, false);
    for (let i = 16; i < 64; i++) {
      const s0 = rotr(w[i - 15], 7) ^ rotr(w[i - 15], 18) ^ (w[i - 15] >>> 3);
      const s1 = rotr(w[i - 2], 17) ^ rotr(w[i - 2], 19) ^ (w[i - 2] >>> 10);
      w[i] = (w[i - 16] + s0 + w[i - 7] + s1) >>> 0;
    }
    let a = h0, b = h1, c = h2, d = h3, e = h4, f = h5, g = h6, h = h7;
    for (let i = 0; i < 64; i++) {
      const S1 = rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25);
      const ch = (e & f) ^ (~e & g);
      const temp1 = (h + S1 + ch + K256[i] + w[i]) >>> 0;
      const S0 = rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22);
      const maj = (a & b) ^ (a & c) ^ (b & c);
      const temp2 = (S0 + maj) >>> 0;
      h = g; g = f; f = e; e = (d + temp1) >>> 0;
      d = c; c = b; b = a; a = (temp1 + temp2) >>> 0;
    }
    h0 = (h0 + a) >>> 0; h1 = (h1 + b) >>> 0; h2 = (h2 + c) >>> 0; h3 = (h3 + d) >>> 0;
    h4 = (h4 + e) >>> 0; h5 = (h5 + f) >>> 0; h6 = (h6 + g) >>> 0; h7 = (h7 + h) >>> 0;
  }

  const out = new Uint8Array(32);
  const odv = new DataView(out.buffer);
  [h0, h1, h2, h3, h4, h5, h6, h7].forEach((v, idx) => odv.setUint32(idx * 4, v, false));
  return out;
}

const B64_CHARS = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

export function base64UrlEncode(bytes: Uint8Array): string {
  let out = "";
  for (let i = 0; i < bytes.length; i += 3) {
    const b0 = bytes[i];
    const b1 = i + 1 < bytes.length ? bytes[i + 1] : 0;
    const b2 = i + 2 < bytes.length ? bytes[i + 2] : 0;
    out += B64_CHARS[b0 >> 2];
    out += B64_CHARS[((b0 & 3) << 4) | (b1 >> 4)];
    if (i + 1 < bytes.length) out += B64_CHARS[((b1 & 15) << 2) | (b2 >> 6)];
    if (i + 2 < bytes.length) out += B64_CHARS[b2 & 63];
  }
  return out;
}

export interface PkceSession {
  providerId: AccountProviderId;
  state: string;
  codeVerifier: string;
  codeChallenge: string;
  redirectUri: string;
  authorizeUrl: string;
}

function randomUrlSafe(len: number): string {
  const bytes = new Uint8Array(len);
  if (typeof globalThis.crypto?.getRandomValues === "function") {
    globalThis.crypto.getRandomValues(bytes);
  } else {
    for (let i = 0; i < len; i++) bytes[i] = Math.floor(Math.random() * 256);
  }
  let s = "";
  for (let i = 0; i < len; i++) s += B64_CHARS[bytes[i] & 63];
  return s;
}

export function buildOAuthPkceSession(
  providerId: AccountProviderId,
  options?: {
    clientId?: string;
    redirectUri?: string;
    fixedVerifier?: string;
    fixedState?: string;
  }
): PkceSession {
  const preset = PROVIDER_CATALOG[providerId];
  const redirectUri = options?.redirectUri || "leftafewthingsout://oauth/callback";
  const codeVerifier = options?.fixedVerifier || randomUrlSafe(64);
  const codeChallenge = base64UrlEncode(sha256Bytes(codeVerifier));
  const state = options?.fixedState || randomUrlSafe(24);

  if (providerId === "openrouter") {
    // OpenRouter supports zero-client-id mobile PKCE directly!
    const u = new URL(preset.oauthAuthorizeUrl || "https://openrouter.ai/auth");
    u.searchParams.set("callback_url", redirectUri);
    u.searchParams.set("code_challenge", codeChallenge);
    u.searchParams.set("code_challenge_method", "S256");
    u.searchParams.set("state", state);
    return { providerId, state, codeVerifier, codeChallenge, redirectUri, authorizeUrl: u.toString() };
  }

  if (preset.oauthAuthorizeUrl && options?.clientId) {
    const u = new URL(preset.oauthAuthorizeUrl);
    u.searchParams.set("response_type", "code");
    u.searchParams.set("client_id", options.clientId);
    u.searchParams.set("redirect_uri", redirectUri);
    u.searchParams.set("code_challenge", codeChallenge);
    u.searchParams.set("code_challenge_method", "S256");
    u.searchParams.set("state", state);
    if (preset.oauthScopes?.length) {
      u.searchParams.set("scope", preset.oauthScopes.join(" "));
    }
    return { providerId, state, codeVerifier, codeChallenge, redirectUri, authorizeUrl: u.toString() };
  }

  // Fallback sign-in & instant mobile token portal when no custom OAuth client_id is set
  return {
    providerId,
    state,
    codeVerifier,
    codeChallenge,
    redirectUri,
    authorizeUrl: preset.consoleKeyUrl,
  };
}

export function parseOAuthCallbackUrl(
  callbackUrl: string,
  expectedState: string
): { ok: true; code?: string; accessToken?: string } | { ok: false; error: string } {
  let u: URL;
  try {
    u = new URL(callbackUrl);
  } catch {
    return { ok: false, error: "Malformed OAuth callback URL" };
  }
  const err = u.searchParams.get("error");
  if (err) return { ok: false, error: `OAuth provider returned error: ${err}` };

  const state = u.searchParams.get("state");
  if (expectedState && state && state !== expectedState) {
    return { ok: false, error: "OAuth state mismatch (CSRF protection triggered)" };
  }

  const code = u.searchParams.get("code") || undefined;
  let accessToken = u.searchParams.get("access_token") || u.searchParams.get("token") || undefined;
  if (!accessToken && u.hash) {
    const hashParams = new URLSearchParams(u.hash.replace(/^#/, ""));
    accessToken = hashParams.get("access_token") || undefined;
  }

  if (!code && !accessToken) {
    return { ok: false, error: "OAuth callback did not contain code or access_token" };
  }
  return { ok: true, ...(code ? { code } : {}), ...(accessToken ? { accessToken } : {}) };
}

export async function exchangeOAuthCodeForToken(
  session: PkceSession,
  code: string,
  options?: { clientId?: string; fetchFn?: typeof fetch }
): Promise<string> {
  const f = options?.fetchFn || fetch;
  const preset = PROVIDER_CATALOG[session.providerId];
  if (!preset.oauthTokenUrl) {
    throw new Error(`Provider ${preset.name} does not define an OAuth token exchange URL`);
  }

  if (session.providerId === "openrouter") {
    const resp = await f(preset.oauthTokenUrl, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        code,
        code_verifier: session.codeVerifier,
        code_challenge_method: "S256",
      }),
    });
    const j = await resp.json();
    if (!resp.ok || !j?.key) throw new Error(j?.error?.message || `OpenRouter OAuth HTTP ${resp.status}`);
    return String(j.key);
  }

  const body = new URLSearchParams({
    grant_type: "authorization_code",
    code,
    redirect_uri: session.redirectUri,
    code_verifier: session.codeVerifier,
    ...(options?.clientId ? { client_id: options.clientId } : {}),
  });
  const resp = await f(preset.oauthTokenUrl, {
    method: "POST",
    headers: { "content-type": "application/x-www-form-urlencoded" },
    body: body.toString(),
  });
  const j = await resp.json();
  if (!resp.ok || !j?.access_token) {
    throw new Error(j?.error_description || j?.error || `OAuth token HTTP ${resp.status}`);
  }
  return String(j.access_token);
}

// ── Multi-Account Round-Robin + 429 Cooldown Scheduler ("Contribute in a Big Way") ──

export class MultiAccountPool {
  private accounts: ConnectedAccount[] = [];
  private rrCursor = 0;

  constructor(initial: ConnectedAccount[] = []) {
    this.accounts = [...initial];
  }

  list(): ConnectedAccount[] {
    return [...this.accounts];
  }

  upsert(account: ConnectedAccount): void {
    const idx = this.accounts.findIndex((a) => a.accountId === account.accountId);
    if (idx >= 0) this.accounts[idx] = account;
    else this.accounts.push(account);
  }

  remove(accountId: string): void {
    this.accounts = this.accounts.filter((a) => a.accountId !== accountId);
  }

  activeCount(nowMs = Date.now()): number {
    return this.accounts.filter(
      (a) => a.enabled && a.credential.trim().length > 0 && a.cooldownUntilMs <= nowMs
    ).length;
  }

  /** Pick the next healthy account in round-robin order, skipping cooling-down accounts. */
  acquireNext(nowMs = Date.now()): ConnectedAccount | null {
    const n = this.accounts.length;
    if (n === 0) return null;
    for (let i = 0; i < n; i++) {
      const idx = (this.rrCursor + i) % n;
      const acc = this.accounts[idx];
      if (acc.enabled && acc.credential.trim().length > 0 && acc.cooldownUntilMs <= nowMs) {
        this.rrCursor = (idx + 1) % n;
        return acc;
      }
    }
    return null;
  }

  markRateLimited(accountId: string, cooldownMs = 45_000, nowMs = Date.now()): void {
    const acc = this.accounts.find((a) => a.accountId === accountId);
    if (acc) acc.cooldownUntilMs = nowMs + cooldownMs;
  }

  recordAttempt(accountId: string, tokensUsed: number, drafted: boolean): void {
    const acc = this.accounts.find((a) => a.accountId === accountId);
    if (!acc) return;
    acc.tokensUsed += Math.max(0, tokensUsed);
    if (drafted) acc.draftedCount += 1;
  }
}

export function maskCredential(cred: string): string {
  const t = cred.trim();
  if (t.length <= 8) return "••••••••";
  return `${t.slice(0, 4)}••••${t.slice(-4)}`;
}
