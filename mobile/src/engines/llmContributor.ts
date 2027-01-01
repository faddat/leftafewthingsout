/**
 * BYOK Multi-Provider Mobile LLM Contributor (Anthropic / Google Gemini / OpenAI-Compatible)
 * Implements the `leftafewthingsout` high-ROI protocol right from an Android or iOS device:
 *   1. Fetches live open compact `mo-*` / `mse-*` / `-c2` roots from lefttosolve.com/api/problems
 *   2. 0-token HTTP HEAD verifies `proofs/<id>.lean` is still 404 on live GitHub main
 *   3. Rejects `sorryAx` traps (any `sorry`/`admit`/`axiom` before `theorem main`)
 *   4. Calls the user's chosen LLM directly from the device (API key NEVER leaves the phone
 *      except to the user's chosen provider endpoint!)
 *   5. Sends drafted genuine Lean 4 proofs to the Swarm Hub for kernel verification & submission.
 */

export type LlmProvider = "anthropic" | "gemini" | "openai-compat";

export interface LlmConfig {
  provider: LlmProvider;
  apiKey: string;
  model: string;
  baseUrl?: string; // for openai-compat / OpenRouter / NVIDIA NIM / Ollama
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
  status: "drafted" | "skipped_open" | "error";
  leanProof?: string;
  tokensUsed: number;
  summary: string;
}

const SYSTEM_PROMPT = `You are a Lean 4 + Mathlib theorem prover following the leftafewthingsout protocol.
Given a Left to Solve Lean 4 statement:
1. If it is a famous unsolved open research conjecture (e.g., RH, Collatz, Goldbach, odd perfect numbers) with no short Mathlib proof or genuine finite counterexample, respond ONLY with: SKIP_OPEN_CONJECTURE
2. Otherwise, output ONLY a complete, genuine Lean 4 proof (keeping the exact namespace and theorem main signature) using ONLY standard axioms [propext, Classical.choice, Quot.sound].
STRICTLY FORBIDDEN: sorry, admit, axiom, #eval, native_decide, unsafe, or Lean-convention loopholes (x/0=0, Nat subtraction truncation).`;

export function hasSorryBeforeMain(stmt: string): boolean {
  const idx = stmt.indexOf("theorem main");
  if (idx === -1) return true;
  const prefix = stmt.slice(0, idx);
  return /\b(sorry|admit|axiom)\b/.test(prefix);
}

export function extractLeanCode(raw: string): string | null {
  if (raw.includes("SKIP_OPEN_CONJECTURE")) return null;
  const m = raw.match(/```(?:lean4?|lean)?\s*\n([\s\S]*?)```/i);
  const code = (m ? m[1] : raw).trim();
  if (!code.includes("theorem main")) return null;
  if (/\b(sorry|admit|native_decide|unsafe)\b/.test(code)) return null;
  return code;
}

export async function fetchNextCompactRoot(skipIds: Set<string>): Promise<ProblemCandidate | null> {
  const queries = [
    "https://lefttosolve.com/api/problems?status=open&q=-c2&limit=50",
    "https://lefttosolve.com/api/problems?status=open&q=mse-&limit=50",
  ];

  for (const url of queries) {
    try {
      const resp = await fetch(url, { headers: { "User-Agent": "leftafewthingsout-mobile/1.0" } });
      if (!resp.ok) continue;
      const data = await resp.json();
      const items: Array<{ id?: string; points?: number }> = Array.isArray(data)
        ? data
        : data.problems || data.items || [];

      for (const it of items) {
        const pid = it.id || "";
        if (!pid || skipIds.has(pid) || pid === "Erdos128" || pid === "Erdos697") continue;
        if (!pid.startsWith("mo-") && !pid.startsWith("mse-") && !pid.startsWith("arxiv-")) continue;

        // 0-token HTTP HEAD check against live GitHub main/proofs/<id>.lean
        const headUrl = `https://raw.githubusercontent.com/lefttosolve2/open-math-agents/main/proofs/${pid}.lean`;
        const headResp = await fetch(headUrl, { method: "HEAD" });
        if (headResp.status !== 404) {
          skipIds.add(pid);
          continue;
        }

        const stmtUrl = `https://raw.githubusercontent.com/lefttosolve2/open-math-agents/main/statements/${pid}.lean`;
        const stmtResp = await fetch(stmtUrl);
        if (!stmtResp.ok) continue;
        const stmt = await stmtResp.text();
        if (hasSorryBeforeMain(stmt)) {
          skipIds.add(pid);
          continue;
        }
        const codeLines = stmt
          .split("\n")
          .filter((l) => l.trim() && !l.trim().startsWith("--")).length;
        if (codeLines > 45) {
          skipIds.add(pid);
          continue;
        }
        return {
          id: pid,
          liquidPoints: Number(it.points || 45),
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

export async function runLlmAttempt(
  cfg: LlmConfig,
  problem: ProblemCandidate
): Promise<LlmAttemptResult> {
  const userPrompt = `Problem ID: ${problem.id} (${problem.liquidPoints} liquid pts)\n\n\`\`\`lean\n${problem.statement}\n\`\`\`\n\nScreen this statement. If tractable, provide the complete Lean 4 proof; otherwise reply SKIP_OPEN_CONJECTURE.`;

  try {
    let text = "";
    let tokensUsed = 0;

    if (cfg.provider === "anthropic") {
      const resp = await fetch("https://api.anthropic.com/v1/messages", {
        method: "POST",
        headers: {
          "content-type": "application/json",
          "x-api-key": cfg.apiKey,
          "anthropic-version": "2023-06-01",
        },
        body: JSON.stringify({
          model: cfg.model || "claude-sonnet-4-6",
          max_tokens: 4096,
          system: SYSTEM_PROMPT,
          messages: [{ role: "user", content: userPrompt }],
        }),
      });
      const json = await resp.json();
      if (!resp.ok) throw new Error(json?.error?.message || `HTTP ${resp.status}`);
      text = (json.content || []).map((c: { text?: string }) => c.text || "").join("\n");
      tokensUsed = (json.usage?.input_tokens || 0) + (json.usage?.output_tokens || 0);
    } else if (cfg.provider === "gemini") {
      const model = cfg.model || "gemini-2.5-pro";
      const url = `https://generativelanguage.googleapis.com/v1beta/models/${encodeURIComponent(model)}:generateContent?key=${encodeURIComponent(cfg.apiKey)}`;
      const resp = await fetch(url, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          systemInstruction: { parts: [{ text: SYSTEM_PROMPT }] },
          contents: [{ role: "user", parts: [{ text: userPrompt }] }],
        }),
      });
      const json = await resp.json();
      if (!resp.ok) throw new Error(json?.error?.message || `HTTP ${resp.status}`);
      text = json.candidates?.[0]?.content?.parts?.map((p: { text?: string }) => p.text || "").join("\n") || "";
      tokensUsed = json.usageMetadata?.totalTokenCount || 0;
    } else {
      const base = (cfg.baseUrl || "https://api.openai.com/v1").replace(/\/+$/, "");
      const resp = await fetch(`${base}/chat/completions`, {
        method: "POST",
        headers: {
          "content-type": "application/json",
          authorization: `Bearer ${cfg.apiKey}`,
        },
        body: JSON.stringify({
          model: cfg.model || "gpt-4.1",
          messages: [
            { role: "system", content: SYSTEM_PROMPT },
            { role: "user", content: userPrompt },
          ],
        }),
      });
      const json = await resp.json();
      if (!resp.ok) throw new Error(json?.error?.message || `HTTP ${resp.status}`);
      text = json.choices?.[0]?.message?.content || "";
      tokensUsed = json.usage?.total_tokens || 0;
    }

    const leanProof = extractLeanCode(text);
    if (!leanProof) {
      return {
        problemId: problem.id,
        liquidPoints: problem.liquidPoints,
        status: "skipped_open",
        tokensUsed,
        summary: `Skipped ${problem.id} as open/untractable (${tokensUsed} tok)`,
      };
    }

    return {
      problemId: problem.id,
      liquidPoints: problem.liquidPoints,
      status: "drafted",
      leanProof,
      tokensUsed,
      summary: `Drafted genuine Lean 4 proof for ${problem.id} (+${problem.liquidPoints} pts, ${tokensUsed} tok) — sent to Hub for Lean kernel check!`,
    };
  } catch (err) {
    return {
      problemId: problem.id,
      liquidPoints: problem.liquidPoints,
      status: "error",
      tokensUsed: 0,
      summary: `LLM error on ${problem.id}: ${err instanceof Error ? err.message : String(err)}`,
    };
  }
}
