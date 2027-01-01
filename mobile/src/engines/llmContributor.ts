/**
 * Multi-Account & BYOK Mobile LLM Theorem Prover v2
 * Supports:
 *   - Antigravity (Neon / Hydrogen / Carbon via OAuth Bearer, Companion Bridge, or API token)
 *   - Google / Gemini (OAuth 2.0 Bearer access_token OR AI Studio API key)
 *   - Grok (xAI), DeepSeek (R1 reasoner + V3), Kimi (Moonshot), Muse, Claude, OpenAI, OpenRouter
 *   - Iterative Lean 4.33.1 compiler error repair (up to 4 attempts in "BIG WAY" mode!)
 *   - Strict on-device credential isolation (keys/tokens NEVER sent to the swarm hub).
 */
import {
  PROVIDER_CATALOG,
  type AccountProviderId,
  type AuthMethod,
  type ConnectedAccount,
} from "../auth/providerCatalog.ts";

export type LlmProvider =
  | "anthropic"
  | "gemini"
  | "openai-compat"
  | AccountProviderId;

export interface LlmConfig {
  provider: LlmProvider;
  apiKey: string;
  model: string;
  baseUrl?: string;
  authMethod?: AuthMethod;
}

export interface ProblemCandidate {
  id: string;
  liquidPoints: number;
  statement: string;
  codeLines: number;
}

export interface LlmAttemptResult {
  problemId: string;
  liquidPoints: number;
  status: "drafted" | "skipped_open" | "rate_limited" | "error";
  leanProof?: string;
  tokensUsed: number;
  summary: string;
}

export interface RepairContext {
  attemptNumber: number;
  previousLeanCode: string;
  compilerFeedback: string;
}

const SYSTEM_PROMPT = `You are a Lean 4.33.1 + Mathlib theorem prover following the leftafewthingsout protocol.
Given a Left to Solve Lean 4 statement:
1. If it is a famous unsolved open research conjecture (e.g., RH, Collatz, Goldbach, P vs NP, odd perfect numbers) with no short Mathlib proof or genuine finite counterexample, respond ONLY with: SKIP_OPEN_CONJECTURE
2. Otherwise, output ONLY a complete, genuine Lean 4 proof or disproof file in a \`\`\`lean ... \`\`\` block (keeping the exact namespace and theorem signature) using ONLY standard axioms [propext, Classical.choice, Quot.sound].
STRICTLY FORBIDDEN: sorry, admit, axiom, #eval, native_decide, unsafe, or Lean-convention loopholes (x/0=0, Nat subtraction truncation).`;

export function hasSorryBeforeMain(stmt: string): boolean {
  const idx = stmt.indexOf("theorem main");
  if (idx === -1) return true;
  const prefix = stmt.slice(0, idx);
  return /\b(sorry|admit|axiom)\b/.test(prefix);
}

export function extractLeanCode(raw: string): string | null {
  if (!raw || raw.includes("SKIP_OPEN_CONJECTURE")) return null;
  // Strip <think>...</think> reasoning blocks emitted by DeepSeek-R1 / Kimi-Thinking / QwQ
  const cleaned = raw.replace(/<think>[\s\S]*?<\/think>/gi, "").trim();
  const m = cleaned.match(/```(?:lean4?|lean)?\s*\n([\s\S]*?)```/i);
  const code = (m ? m[1] : cleaned).trim();
  if (!code.includes("theorem main") && !code.includes("OMA.solution") && !code.includes("OMA.disproof")) {
    return null;
  }
  if (/\b(sorry|admit|native_decide|unsafe)\b/.test(code)) return null;
  if (/^\s*axiom\s+/m.test(code) || /^\s*#eval\b/m.test(code)) return null;
  return code;
}

export function buildProverUserPrompt(
  problem: ProblemCandidate,
  repair?: RepairContext
): string {
  if (!repair) {
    return `Problem ID: ${problem.id} (${problem.liquidPoints} liquid pts)\n\n\`\`\`lean\n${problem.statement}\n\`\`\`\n\nScreen this statement. If tractable, provide the complete Lean 4 proof (or OMA.disproof); otherwise reply SKIP_OPEN_CONJECTURE.`;
  }
  return `Problem ID: ${problem.id} — Lean 4.33.1 Repair Attempt ${repair.attemptNumber}\n\nOriginal Statement:\n\`\`\`lean\n${problem.statement}\n\`\`\`\n\nYour Previous Attempt:\n\`\`\`lean\n${repair.previousLeanCode}\n\`\`\`\n\nExact Lean 4.33.1 Compiler Error Output:\n\`\`\`text\n${repair.compilerFeedback.slice(-2400)}\n\`\`\`\n\nFix the exact Lean compiler errors above and return the complete corrected Lean 4 file inside \`\`\`lean ... \`\`\`.`;
}

export async function fetchNextCompactRoot(
  skipIds: Set<string>,
  fetchFn: typeof fetch = fetch
): Promise<ProblemCandidate | null> {
  const queries = [
    "https://lefttosolve.com/api/problems?status=open&q=-c2&limit=50",
    "https://lefttosolve.com/api/problems?status=open&q=mse-&limit=50",
  ];

  for (const url of queries) {
    try {
      const resp = await fetchFn(url, { headers: { "User-Agent": "leftafewthingsout-mobile/2.0" } });
      if (!resp.ok) continue;
      const data = await resp.json();
      const items: Array<{ id?: string; points?: number }> = Array.isArray(data)
        ? data
        : data.problems || data.items || [];

      for (const it of items) {
        const pid = it.id || "";
        if (!pid || skipIds.has(pid) || pid === "Erdos128" || pid === "Erdos697") continue;
        if (
          !pid.startsWith("mo-") &&
          !pid.startsWith("mse-") &&
          !pid.startsWith("arxiv-") &&
          !pid.startsWith("oeis-")
        ) {
          continue;
        }

        const headUrl = `https://raw.githubusercontent.com/lefttosolve2/open-math-agents/main/proofs/${pid}.lean`;
        const headResp = await fetchFn(headUrl, { method: "HEAD" });
        if (headResp.status !== 404) {
          skipIds.add(pid);
          continue;
        }

        const stmtUrl = `https://raw.githubusercontent.com/lefttosolve2/open-math-agents/main/statements/${pid}.lean`;
        const stmtResp = await fetchFn(stmtUrl);
        if (!stmtResp.ok) continue;
        const stmt = await stmtResp.text();
        if (hasSorryBeforeMain(stmt)) {
          skipIds.add(pid);
          continue;
        }
        const codeLines = stmt
          .split("\n")
          .filter((l) => l.trim() && !l.trim().startsWith("--")).length;
        if (codeLines > 60) {
          skipIds.add(pid);
          continue;
        }
        return {
          id: pid,
          liquidPoints: Number(it.points || 46),
          statement: stmt,
          codeLines,
        };
      }
    } catch {
      // try next query
    }
  }
  return null;
}

export function accountToLlmConfig(account: ConnectedAccount): LlmConfig {
  return {
    provider: account.providerId,
    apiKey: account.credential,
    model: account.model,
    baseUrl: account.baseUrl,
    authMethod: account.authMethod,
  };
}

function resolveWireAndEndpoint(cfg: LlmConfig): {
  wire: "gemini" | "anthropic" | "openai_compat" | "antigravity_bridge";
  baseUrl: string;
  defaultModel: string;
} {
  if (cfg.provider === "anthropic") {
    return {
      wire: "anthropic",
      baseUrl: (cfg.baseUrl || "https://api.anthropic.com/v1").replace(/\/+$/, ""),
      defaultModel: "claude-sonnet-4-6",
    };
  }
  if (cfg.provider === "gemini" || cfg.provider === "google") {
    return {
      wire: "gemini",
      baseUrl: (cfg.baseUrl || "https://generativelanguage.googleapis.com/v1beta").replace(/\/+$/, ""),
      defaultModel: "gemini-2.5-pro",
    };
  }
  if (cfg.provider === "openai-compat") {
    return {
      wire: "openai_compat",
      baseUrl: (cfg.baseUrl || "https://api.openai.com/v1").replace(/\/+$/, ""),
      defaultModel: "gpt-4.1",
    };
  }
  const preset = PROVIDER_CATALOG[cfg.provider as AccountProviderId];
  if (preset) {
    return {
      wire: preset.wireProtocol,
      baseUrl: (cfg.baseUrl || preset.defaultBaseUrl).replace(/\/+$/, ""),
      defaultModel: preset.defaultModel,
    };
  }
  return {
    wire: "openai_compat",
    baseUrl: (cfg.baseUrl || "https://api.openai.com/v1").replace(/\/+$/, ""),
    defaultModel: "gpt-4.1",
  };
}

export async function runLlmAttempt(
  cfg: LlmConfig,
  problem: ProblemCandidate,
  options?: { repair?: RepairContext; fetchFn?: typeof fetch }
): Promise<LlmAttemptResult> {
  const f = options?.fetchFn || fetch;
  const userPrompt = buildProverUserPrompt(problem, options?.repair);
  const { wire, baseUrl, defaultModel } = resolveWireAndEndpoint(cfg);
  const model = cfg.model || defaultModel;
  const cred = cfg.apiKey.trim();

  try {
    let text = "";
    let tokensUsed = 0;

    if (wire === "anthropic") {
      const resp = await f(`${baseUrl}/messages`, {
        method: "POST",
        headers: {
          "content-type": "application/json",
          "x-api-key": cred,
          "anthropic-version": "2023-06-01",
        },
        body: JSON.stringify({
          model,
          max_tokens: 4096,
          system: SYSTEM_PROMPT,
          messages: [{ role: "user", content: userPrompt }],
        }),
      });
      if (resp.status === 429) {
        return {
          problemId: problem.id,
          liquidPoints: problem.liquidPoints,
          status: "rate_limited",
          tokensUsed: 0,
          summary: `Rate limited (429) on ${cfg.provider}/${model} — rotating to next account`,
        };
      }
      const json = await resp.json();
      if (!resp.ok) throw new Error(json?.error?.message || `HTTP ${resp.status}`);
      text = (json.content || []).map((c: { text?: string }) => c.text || "").join("\n");
      tokensUsed = (json.usage?.input_tokens || 0) + (json.usage?.output_tokens || 0);
    } else if (wire === "gemini" || (wire === "antigravity_bridge" && cred.startsWith("ya29."))) {
      // Supports BOTH Google OAuth 2.0 Bearer tokens (`ya29...` or authMethod === 'oauth_pkce') AND AI Studio API keys (`AIza...`)
      const isOAuthBearer =
        cfg.authMethod === "oauth_pkce" || cred.startsWith("ya29.") || !cred.startsWith("AIza");
      const geminiBase =
        wire === "antigravity_bridge"
          ? "https://generativelanguage.googleapis.com/v1beta"
          : baseUrl;
      const resolvedModel = model.startsWith("gemini-neon") || model.startsWith("gemini-hydrogen")
        ? "gemini-2.5-pro"
        : model.startsWith("gemini-carbon")
          ? "gemini-2.5-flash"
          : model;
      const url = isOAuthBearer
        ? `${geminiBase}/models/${encodeURIComponent(resolvedModel)}:generateContent`
        : `${geminiBase}/models/${encodeURIComponent(resolvedModel)}:generateContent?key=${encodeURIComponent(cred)}`;
      const headers: Record<string, string> = { "content-type": "application/json" };
      if (isOAuthBearer) headers.authorization = `Bearer ${cred}`;

      const resp = await f(url, {
        method: "POST",
        headers,
        body: JSON.stringify({
          systemInstruction: { parts: [{ text: SYSTEM_PROMPT }] },
          contents: [{ role: "user", parts: [{ text: userPrompt }] }],
        }),
      });
      if (resp.status === 429) {
        return {
          problemId: problem.id,
          liquidPoints: problem.liquidPoints,
          status: "rate_limited",
          tokensUsed: 0,
          summary: `Rate limited (429) on ${cfg.provider}/${model} — rotating to next account`,
        };
      }
      const json = await resp.json();
      if (!resp.ok) throw new Error(json?.error?.message || `HTTP ${resp.status}`);
      text =
        json.candidates?.[0]?.content?.parts?.map((p: { text?: string }) => p.text || "").join("\n") ||
        "";
      tokensUsed = json.usageMetadata?.totalTokenCount || 0;
    } else {
      // OpenAI-compatible wire protocol: Antigravity Companion Gateway, Grok (xAI), DeepSeek (R1/V3),
      // Kimi (Moonshot), Muse, OpenAI, and OpenRouter!
      const headers: Record<string, string> = {
        "content-type": "application/json",
        authorization: `Bearer ${cred}`,
      };
      if (cfg.provider === "openrouter") {
        headers["HTTP-Referer"] = "https://github.com/faddat/leftafewthingsout";
        headers["X-Title"] = "LeftAFewThingsOut Mobile Prover";
      }
      const resp = await f(`${baseUrl}/chat/completions`, {
        method: "POST",
        headers,
        body: JSON.stringify({
          model,
          messages: [
            { role: "system", content: SYSTEM_PROMPT },
            { role: "user", content: userPrompt },
          ],
        }),
      });
      if (resp.status === 429) {
        return {
          problemId: problem.id,
          liquidPoints: problem.liquidPoints,
          status: "rate_limited",
          tokensUsed: 0,
          summary: `Rate limited (429) on ${cfg.provider}/${model} — rotating to next account`,
        };
      }
      const json = await resp.json();
      if (!resp.ok) throw new Error(json?.error?.message || `HTTP ${resp.status}`);
      const msg = json.choices?.[0]?.message || {};
      // DeepSeek-R1 & Kimi-Thinking return `content` alongside `reasoning_content`
      text = String(msg.content || "");
      tokensUsed = Number(json.usage?.total_tokens || 0);
    }

    const leanProof = extractLeanCode(text);
    if (!leanProof) {
      return {
        problemId: problem.id,
        liquidPoints: problem.liquidPoints,
        status: "skipped_open",
        tokensUsed,
        summary: `Skipped ${problem.id} as open/untractable via ${cfg.provider}/${model} (${tokensUsed} tok)`,
      };
    }

    return {
      problemId: problem.id,
      liquidPoints: problem.liquidPoints,
      status: "drafted",
      leanProof,
      tokensUsed,
      summary: `Drafted Lean 4 proof for ${problem.id} via ${cfg.provider}/${model} (+${problem.liquidPoints} pts, ${tokensUsed} tok)!`,
    };
  } catch (err) {
    return {
      problemId: problem.id,
      liquidPoints: problem.liquidPoints,
      status: "error",
      tokensUsed: 0,
      summary: `LLM error (${cfg.provider}/${model}) on ${problem.id}: ${err instanceof Error ? err.message : String(err)}`,
    };
  }
}
