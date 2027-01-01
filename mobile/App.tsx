import React, { useEffect, useRef, useState } from "react";
import {
  Linking,
  Platform,
  SafeAreaView,
  ScrollView,
  StyleSheet,
  Switch,
  Text,
  TextInput,
  TouchableOpacity,
  View,
} from "react-native";
import { StatusBar } from "expo-status-bar";
import {
  buildOAuthPkceSession,
  CONTRIBUTION_SCALES,
  exchangeOAuthCodeForToken,
  maskCredential,
  MultiAccountPool,
  parseOAuthCallbackUrl,
  PROVIDER_CATALOG,
  PROVIDER_LIST,
  type AccountProviderId,
  type AuthMethod,
  type ConnectedAccount,
  type ContributionScalePreset,
  type PkceSession,
} from "./src/auth/providerCatalog.ts";
import { runCpuSlice, type VerifiedHit } from "./src/engines/cpuHunter.ts";
import { detectGpuBackend, dispatchGpuSlice } from "./src/engines/gpuBridge.ts";
import {
  accountToLlmConfig,
  fetchNextCompactRoot,
  runLlmAttempt,
  type ProblemCandidate,
} from "./src/engines/llmContributor.ts";
import {
  leasePublicProblem,
  registerPublicNode,
  submitPublicProof,
  type PublicNodeCredentials,
} from "./src/swarm/publicNodeClient.ts";
import {
  deriveDisjointMobileCursors,
  fetchSwarmHealth,
  postHeartbeat,
  reportHitToSwarm,
} from "./src/swarm/swarmClient.ts";
import { parseSwarmInvite } from "./src/swarm/ticketParser.ts";

export default function App() {
  const [peerId] = useState(
    () => `mobile-${Platform.OS}-${Math.random().toString(36).slice(2, 8)}`
  );
  const initialCursors = useRef(deriveDisjointMobileCursors(peerId));

  // Contribution scale ("Eco 1x" | "Turbo 3x" | "BIG WAY 6x Max")
  const [scale, setScale] = useState<ContributionScalePreset>(CONTRIBUTION_SCALES[2]);
  const [cpuEnabled, setCpuEnabled] = useState(true);
  const [gpuEnabled, setGpuEnabled] = useState(true);
  const [llmEnabled, setLlmEnabled] = useState(true);
  const [running, setRunning] = useState(false);

  // Public Contributor Handle & Swarm / Iroh Hub Connection
  const [contributorHandle, setContributorHandle] = useState(
    () => `mobile_${Math.random().toString(36).slice(2, 7)}`
  );
  const [payoutAddress, setPayoutAddress] = useState("");
  const [hubInput, setHubInput] = useState("http://127.0.0.1:7420");
  const [hubUrl, setHubUrl] = useState("http://127.0.0.1:7420");
  const [swarmStatus, setSwarmStatus] = useState("Disconnected");
  const [peersOnline, setPeersOnline] = useState(0);
  const publicCredsRef = useRef<PublicNodeCredentials | null>(null);

  // Multi-Account Sign-In State (Antigravity, Google, Grok, DeepSeek, Kimi, Muse, Claude, OpenAI, OpenRouter)
  const [selectedProvider, setSelectedProvider] = useState<AccountProviderId>("antigravity");
  const [authMethod, setAuthMethod] = useState<AuthMethod>("oauth_pkce");
  const [credentialInput, setCredentialInput] = useState("");
  const [modelInput, setModelInput] = useState(PROVIDER_CATALOG.antigravity.defaultModel);
  const [baseUrlInput, setBaseUrlInput] = useState(PROVIDER_CATALOG.antigravity.defaultBaseUrl);
  const [oauthClientId, setOauthClientId] = useState("");
  const [accounts, setAccounts] = useState<ConnectedAccount[]>([]);
  const poolRef = useRef(new MultiAccountPool([]));
  const pendingPkceRef = useRef<PkceSession | null>(null);

  // Live Telemetry
  const [gpuInfo, setGpuInfo] = useState("Detecting GPU...");
  const [cpuTested, setCpuTested] = useState(0);
  const [gpuTested, setGpuTested] = useState(0);
  const [llmDrafted, setLlmDrafted] = useState(0);
  const [llmVerified, setLlmVerified] = useState(0);
  const [llmTokens, setLlmTokens] = useState(0);
  const [hits, setHits] = useState<VerifiedHit[]>([]);
  const [logs, setLogs] = useState<string[]>([
    "Connect one or more accounts (Antigravity, Google, Grok, DeepSeek, Kimi, Muse, etc.) to contribute in a BIG WAY.",
  ]);

  const cursor1 = useRef<bigint>(initialCursors.current.startA000215);
  const cursor2 = useRef<bigint>(initialCursors.current.startA085053);
  const skippedRoots = useRef<Set<string>>(new Set());
  const runningRef = useRef(false);
  runningRef.current = running;

  const appendLog = (msg: string) => {
    const ts = new Date().toLocaleTimeString();
    setLogs((prev) => [`[${ts}] ${msg}`, ...prev].slice(0, 50));
  };

  const syncPoolState = () => {
    setAccounts(poolRef.current.list());
  };

  useEffect(() => {
    detectGpuBackend().then((g) => setGpuInfo(`${g.backend}: ${g.deviceName}`));
  }, []);

  // Deep-link OAuth 2.0 PKCE callback listener (`leftafewthingsout://oauth/callback?...`)
  useEffect(() => {
    const handleDeepLink = async (event: { url: string }) => {
      const url = event.url || "";
      if (url.startsWith("leftafewthingsout://connect")) {
        const parsed = parseSwarmInvite(url);
        if (parsed.ok && parsed.hubUrl) {
          setHubInput(parsed.hubUrl);
          setHubUrl(parsed.hubUrl);
          appendLog(`Connected swarm invite -> ${parsed.hubUrl}`);
        }
        return;
      }
      if (!url.includes("oauth/callback")) return;
      const pkce = pendingPkceRef.current;
      if (!pkce) return;
      const parsed = parseOAuthCallbackUrl(url, pkce.state);
      if (!parsed.ok) {
        appendLog(`OAuth error: ${parsed.error}`);
        return;
      }
      try {
        const token =
          parsed.accessToken ||
          (parsed.code
            ? await exchangeOAuthCodeForToken(pkce, parsed.code, {
                clientId: oauthClientId.trim() || undefined,
              })
            : "");
        if (!token) return;
        const preset = PROVIDER_CATALOG[pkce.providerId];
        const acc: ConnectedAccount = {
          accountId: `${pkce.providerId}-${Date.now().toString(36)}`,
          providerId: pkce.providerId,
          label: `${preset.name} (OAuth)`,
          authMethod: "oauth_pkce",
          credential: token,
          model: preset.defaultModel,
          baseUrl: preset.defaultBaseUrl,
          enabled: true,
          cooldownUntilMs: 0,
          draftedCount: 0,
          verifiedCount: 0,
          tokensUsed: 0,
        };
        poolRef.current.upsert(acc);
        syncPoolState();
        pendingPkceRef.current = null;
        appendLog(`Signed in with ${preset.name} OAuth (${acc.model})!`);
      } catch (e) {
        appendLog(`OAuth token exchange failed: ${e instanceof Error ? e.message : String(e)}`);
      }
    };

    const sub = Linking.addEventListener("url", handleDeepLink);
    Linking.getInitialURL().then((u) => {
      if (u) handleDeepLink({ url: u });
    });
    return () => sub.remove();
  }, [oauthClientId]);

  const onSelectProvider = (pid: AccountProviderId) => {
    const preset = PROVIDER_CATALOG[pid];
    setSelectedProvider(pid);
    setAuthMethod(preset.defaultAuth);
    setModelInput(preset.defaultModel);
    setBaseUrlInput(preset.defaultBaseUrl);
  };

  const onStartOAuthSignIn = async () => {
    const preset = PROVIDER_CATALOG[selectedProvider];
    const session = buildOAuthPkceSession(selectedProvider, {
      clientId: oauthClientId.trim() || undefined,
    });
    pendingPkceRef.current = session;
    appendLog(`Opening ${preset.name} Sign-In (${session.authorizeUrl.slice(0, 48)}...)...`);
    try {
      await Linking.openURL(session.authorizeUrl);
    } catch (e) {
      appendLog(`Could not open browser: ${e instanceof Error ? e.message : String(e)}`);
    }
  };

  const onAddAccountCredential = () => {
    const cred = credentialInput.trim();
    if (cred.length < 8) {
      appendLog("Enter a valid session token, OAuth token, or API key first.");
      return;
    }
    const preset = PROVIDER_CATALOG[selectedProvider];
    const acc: ConnectedAccount = {
      accountId: `${selectedProvider}-${Date.now().toString(36)}`,
      providerId: selectedProvider,
      label: `${preset.name} (${modelInput.trim() || preset.defaultModel})`,
      authMethod,
      credential: cred,
      model: modelInput.trim() || preset.defaultModel,
      baseUrl: baseUrlInput.trim() || preset.defaultBaseUrl,
      enabled: true,
      cooldownUntilMs: 0,
      draftedCount: 0,
      verifiedCount: 0,
      tokensUsed: 0,
    };
    poolRef.current.upsert(acc);
    syncPoolState();
    setCredentialInput("");
    appendLog(`Added ${preset.name} account to multi-account prover pool (${maskCredential(cred)}).`);
  };

  // Acquire next problem: prefer atomic Hub v3.1 `/public/lease` (zero collision!), fallback to GitHub 404 sniper
  const leaseOrFetchNextProblem = async (): Promise<{
    candidate: ProblemCandidate;
    leasedViaHub: boolean;
  } | null> => {
    try {
      if (!publicCredsRef.current) {
        publicCredsRef.current = await registerPublicNode(hubUrl, {
          handle: contributorHandle.trim() || peerId.replace(/[^a-zA-Z0-9_-]/g, "_"),
          payoutAddress: payoutAddress.trim() || undefined,
          llmProvider: "mobile-multi-account-pool",
          capabilities: ["byo-llm", "lean4-repair-loop", Platform.OS],
        });
        appendLog(`Registered Public Node ${publicCredsRef.current.nodeId} (@${publicCredsRef.current.handle})`);
      }
      const lease = await leasePublicProblem(hubUrl, publicCredsRef.current, 900);
      if (lease) {
        const stmtResp = await fetch(lease.statementRawUrl);
        if (stmtResp.ok) {
          const stmt = await stmtResp.text();
          return {
            candidate: {
              id: lease.problemId,
              liquidPoints: lease.liquidPoints,
              statement: stmt,
              codeLines: lease.codeLines,
            },
            leasedViaHub: true,
          };
        }
      }
    } catch {
      // Hub unreachable or queue empty -> seamless direct GitHub 404 fallback
    }
    const direct = await fetchNextCompactRoot(skippedRoots.current);
    return direct ? { candidate: direct, leasedViaHub: false } : null;
  };

  // Poll Hub v3.1 `GET /public/node/<nodeId>` for Lean 4.33.1 verification result (up to ~35s)
  const pollSubmissionOutcome = async (
    nodeId: string,
    submissionId: string
  ): Promise<{ status: "verified_submitted" | "rejected" | "pending"; feedback: string }> => {
    const base = hubUrl.replace(/\/+$/, "");
    for (let i = 0; i < 12; i++) {
      await new Promise((r) => setTimeout(r, 3000));
      try {
        const resp = await fetch(`${base}/public/node/${encodeURIComponent(nodeId)}`);
        if (!resp.ok) break;
        const j = await resp.json();
        const row = (j.submissions || []).find(
          (s: { submission_id?: string }) => s.submission_id === submissionId
        );
        if (row?.status === "verified_submitted") {
          return { status: "verified_submitted", feedback: String(row.feedback || "") };
        }
        if (row?.status === "rejected") {
          return { status: "rejected", feedback: String(row.feedback || "") };
        }
      } catch {
        break;
      }
    }
    return { status: "pending", feedback: "" };
  };

  // Main multi-lane ("BIG WAY") CPU + GPU + Multi-Account LLM Prover Loop
  useEffect(() => {
    if (!running) return;
    let cancelled = false;

    const loopCpuGpu = async () => {
      while (!cancelled && runningRef.current) {
        const sleepMs = Math.max(30, Math.round((100 - Math.min(85, scale.thermalCapPct)) * 7));

        if (cpuEnabled) {
          const res = runCpuSlice(cursor1.current, cursor2.current, 192);
          cursor1.current = res.cursorA000215;
          cursor2.current = res.cursorA085053;
          setCpuTested((c) => c + res.tested);
          for (const h of res.hits) {
            setHits((prev) => [h, ...prev]);
            appendLog(`CPU HIT_CONFIRMED: ${h.problemId} (${h.witness})!`);
            reportHitToSwarm(hubUrl, peerId, h).catch(() => {});
          }
        }

        if (gpuEnabled) {
          const gRes = await dispatchGpuSlice(cursor1.current, cursor2.current, scale.gpuBatchSize);
          if (gRes.tested > 0) {
            cursor1.current = gRes.nextA000215;
            cursor2.current = gRes.nextA085053;
            setGpuTested((g) => g + gRes.tested);
            for (const h of gRes.hits) {
              setHits((prev) => [h, ...prev]);
              appendLog(`GPU HIT_CONFIRMED: ${h.problemId} (${h.witness})!`);
              reportHitToSwarm(hubUrl, peerId, h).catch(() => {});
            }
          }
        }

        await new Promise((r) => setTimeout(r, sleepMs));
      }
    };

    // Launch `scale.parallelLlmLanes` parallel theorem-proving workers across all signed-in accounts!
    const runSingleLlmLane = async (laneIdx: number) => {
      while (!cancelled && runningRef.current) {
        if (!llmEnabled || poolRef.current.activeCount() === 0) {
          await new Promise((r) => setTimeout(r, 2500));
          continue;
        }
        const acquired = await leaseOrFetchNextProblem();
        if (!acquired) {
          await new Promise((r) => setTimeout(r, 12000));
          continue;
        }
        const { candidate, leasedViaHub } = acquired;
        skippedRoots.current.add(candidate.id);

        let prevCode = "";
        let compilerFeedback = "";
        for (let attempt = 1; attempt <= scale.maxRepairAttempts; attempt++) {
          if (cancelled || !runningRef.current) break;
          const acc = poolRef.current.acquireNext();
          if (!acc) {
            await new Promise((r) => setTimeout(r, 4000));
            break;
          }

          appendLog(
            `[Lane ${laneIdx + 1}] ${acc.label} -> ${candidate.id} (try ${attempt}/${scale.maxRepairAttempts}, ${candidate.liquidPoints} pts)`
          );
          const res = await runLlmAttempt(accountToLlmConfig(acc), candidate, {
            repair:
              attempt > 1
                ? {
                    attemptNumber: attempt,
                    previousLeanCode: prevCode,
                    compilerFeedback,
                  }
                : undefined,
          });

          if (res.status === "rate_limited") {
            poolRef.current.markRateLimited(acc.accountId, 45_000);
            syncPoolState();
            appendLog(res.summary);
            attempt -= 1; // retry immediately on next signed-in account!
            continue;
          }

          poolRef.current.recordAttempt(acc.accountId, res.tokensUsed, res.status === "drafted");
          syncPoolState();
          setLlmTokens((t) => t + res.tokensUsed);
          appendLog(res.summary);

          if (res.status !== "drafted" || !res.leanProof) break;
          setLlmDrafted((d) => d + 1);
          prevCode = res.leanProof;

          if (leasedViaHub && publicCredsRef.current) {
            try {
              const receipt = await submitPublicProof(hubUrl, publicCredsRef.current, {
                problemId: candidate.id,
                leanCode: res.leanProof,
                llmModel: `${acc.providerId}:${acc.model}`,
              });
              appendLog(
                `[Lane ${laneIdx + 1}] Queued on Hub Ledger #${receipt.ledgerIndex} (${receipt.submissionId}) — awaiting Lean 4.33.1 check...`
              );
              const outcome = await pollSubmissionOutcome(
                publicCredsRef.current.nodeId,
                receipt.submissionId
              );
              if (outcome.status === "verified_submitted") {
                setLlmVerified((v) => v + 1);
                appendLog(
                  `VERIFIED & SUBMITTED: ${candidate.id} (+${candidate.liquidPoints} liquid pts via ${acc.label})!`
                );
                break;
              }
              if (outcome.status === "rejected" && outcome.feedback) {
                compilerFeedback = outcome.feedback;
                appendLog(
                  `[Lane ${laneIdx + 1}] Lean feedback received on ${candidate.id} — repairing (next try)...`
                );
                continue;
              }
              break;
            } catch {
              // Fallback to /hit
            }
          }

          await reportHitToSwarm(hubUrl, peerId, {
            problemId: res.problemId,
            liquidPoints: res.liquidPoints,
            leanProof: res.leanProof,
            engine: "llm",
          }).catch(() => {});
          break;
        }
        await new Promise((r) => setTimeout(r, 800));
      }
    };

    const loopHeartbeat = async () => {
      while (!cancelled && runningRef.current) {
        try {
          await postHeartbeat(hubUrl, {
            peer: peerId,
            tier: "public",
            os: Platform.OS,
            gpu: gpuInfo,
            scale_mode: scale.id,
            connected_accounts: poolRef.current.list().map((a) => `${a.providerId}:${a.model}`),
            cpu_enabled: cpuEnabled,
            gpu_enabled: gpuEnabled,
            llm_enabled: llmEnabled,
            cpu_tested: cpuTested,
            gpu_tested: gpuTested,
            llm_drafted: llmDrafted,
            llm_verified: llmVerified,
          });
          const health = await fetchSwarmHealth(hubUrl);
          setPeersOnline(health.peersOnline);
          setSwarmStatus(`Connected (${health.hubHost || "Iroh Hub"})`);
        } catch {
          setSwarmStatus("Direct Mode (Hub offline)");
        }
        await new Promise((r) => setTimeout(r, 15000));
      }
    };

    loopCpuGpu();
    for (let lane = 0; lane < scale.parallelLlmLanes; lane++) {
      runSingleLlmLane(lane);
    }
    loopHeartbeat();

    return () => {
      cancelled = true;
    };
  }, [running, scale, cpuEnabled, gpuEnabled, llmEnabled, hubUrl]);

  const activePreset = PROVIDER_CATALOG[selectedProvider];

  return (
    <SafeAreaView style={styles.root}>
      <StatusBar style="light" />
      <ScrollView contentContainerStyle={styles.container}>
        <Text style={styles.title}>LeftAFewThingsOut</Text>
        <Text style={styles.subtitle}>
          Multi-Account Theorem Prover & Native Metal/GLES GPU Swarm
        </Text>

        {/* Contribution Scale Selector: Eco / Turbo / BIG WAY (6x) */}
        <View style={styles.card}>
          <Text style={styles.cardTitle}>Contribution Scale</Text>
          <View style={styles.providerRow}>
            {CONTRIBUTION_SCALES.map((s) => (
              <TouchableOpacity
                key={s.id}
                style={[styles.chip, scale.id === s.id && styles.chipBigActive]}
                onPress={() => setScale(s)}
              >
                <Text style={styles.chipText}>{s.label}</Text>
              </TouchableOpacity>
            ))}
          </View>
          <Text style={styles.rowSub}>{scale.description}</Text>
        </View>

        {/* Master Start/Stop */}
        <TouchableOpacity
          style={[styles.primaryBtn, running ? styles.stopBtn : styles.startBtn]}
          onPress={() => {
            setRunning((r) => !r);
            appendLog(
              running
                ? "Paused contribution engines."
                : `Started ${scale.label} (${scale.parallelLlmLanes} parallel prover lanes + GPU/CPU)!`
            );
          }}
        >
          <Text style={styles.primaryBtnText}>
            {running ? "STOP CONTRIBUTING" : `START CONTRIBUTING (${scale.label.toUpperCase()})`}
          </Text>
        </TouchableOpacity>

        {/* Live Telemetry Cards */}
        <View style={styles.statsRow}>
          <View style={styles.statCard}>
            <Text style={styles.statNum}>{accounts.length}</Text>
            <Text style={styles.statLabel}>Accounts</Text>
          </View>
          <View style={styles.statCard}>
            <Text style={styles.statNum}>{llmDrafted}</Text>
            <Text style={styles.statLabel}>Drafts / {llmVerified} OK</Text>
          </View>
          <View style={styles.statCard}>
            <Text style={styles.statNum}>{(cpuTested + gpuTested).toLocaleString()}</Text>
            <Text style={styles.statLabel}>GPU+CPU</Text>
          </View>
        </View>

        {/* 1. Multi-Account Sign-In & Prover Pool */}
        <View style={styles.card}>
          <View style={styles.toggleRow}>
            <View style={{ flex: 1 }}>
              <Text style={styles.cardTitle}>
                1. Connect AI Accounts ({scale.parallelLlmLanes}x Parallel Pool)
              </Text>
              <Text style={styles.rowSub}>
                Pool Antigravity, Google, Grok, DeepSeek, Kimi, Muse & more simultaneously. Tokens:{" "}
                {llmTokens.toLocaleString()}
              </Text>
            </View>
            <Switch value={llmEnabled} onValueChange={setLlmEnabled} />
          </View>

          {/* Provider Picker */}
          <View style={styles.providerRow}>
            {PROVIDER_LIST.map((p) => (
              <TouchableOpacity
                key={p.id}
                style={[styles.chip, selectedProvider === p.id && styles.chipActive]}
                onPress={() => onSelectProvider(p.id)}
              >
                <Text style={styles.chipText}>
                  [{p.badge}] {p.name}
                </Text>
              </TouchableOpacity>
            ))}
          </View>

          <Text style={styles.rowSub}>{activePreset.tagline}</Text>

          {/* 1-Tap Browser OAuth / Token Portal Sign-In */}
          <TouchableOpacity style={styles.oauthBtn} onPress={onStartOAuthSignIn}>
            <Text style={styles.oauthBtnText}>
              {activePreset.supportedAuth.includes("oauth_pkce")
                ? `Sign in with ${activePreset.name} Account (OAuth / Token)`
                : `Open ${activePreset.name} API Key Console`}
            </Text>
          </TouchableOpacity>

          {/* Recommended Model Chips */}
          <View style={styles.providerRow}>
            {activePreset.recommendedModels.map((m) => (
              <TouchableOpacity
                key={m}
                style={[styles.chip, modelInput === m && styles.chipActive]}
                onPress={() => setModelInput(m)}
              >
                <Text style={styles.chipText}>{m}</Text>
              </TouchableOpacity>
            ))}
          </View>

          <TextInput
            style={styles.input}
            placeholder="Model ID"
            placeholderTextColor="#7a869a"
            value={modelInput}
            onChangeText={setModelInput}
            autoCapitalize="none"
          />
          <TextInput
            style={styles.input}
            placeholder={`Paste ${activePreset.name} OAuth Token / Session / API Key (stays on-device)`}
            placeholderTextColor="#7a869a"
            value={credentialInput}
            onChangeText={setCredentialInput}
            secureTextEntry
            autoCapitalize="none"
          />
          <TextInput
            style={styles.input}
            placeholder="Endpoint Base URL (override for local Antigravity / proxy)"
            placeholderTextColor="#7a869a"
            value={baseUrlInput}
            onChangeText={setBaseUrlInput}
            autoCapitalize="none"
          />
          {activePreset.supportedAuth.includes("oauth_pkce") && selectedProvider !== "openrouter" && (
            <TextInput
              style={styles.input}
              placeholder="Optional Custom OAuth Client ID (for direct PKCE redirect)"
              placeholderTextColor="#7a869a"
              value={oauthClientId}
              onChangeText={setOauthClientId}
              autoCapitalize="none"
            />
          )}

          <TouchableOpacity style={styles.addAccBtn} onPress={onAddAccountCredential}>
            <Text style={styles.addAccBtnText}>+ Add {activePreset.name} Account to Pool</Text>
          </TouchableOpacity>

          {/* Connected Accounts List */}
          {accounts.length > 0 && (
            <View style={{ gap: 6, marginTop: 4 }}>
              <Text style={styles.rowLabel}>Active Multi-Account Pool ({accounts.length}):</Text>
              {accounts.map((acc) => {
                const cooling = acc.cooldownUntilMs > Date.now();
                return (
                  <View key={acc.accountId} style={styles.accountRow}>
                    <View style={{ flex: 1 }}>
                      <Text style={styles.accountLabel}>
                        {acc.label} {cooling ? "(429 Cooldown)" : "• Ready"}
                      </Text>
                      <Text style={styles.rowSub}>
                        {maskCredential(acc.credential)} | Proofs: {acc.draftedCount} | Tok:{" "}
                        {acc.tokensUsed.toLocaleString()}
                      </Text>
                    </View>
                    <TouchableOpacity
                      style={styles.removeBtn}
                      onPress={() => {
                        poolRef.current.remove(acc.accountId);
                        syncPoolState();
                      }}
                    >
                      <Text style={styles.removeBtnText}>Remove</Text>
                    </TouchableOpacity>
                  </View>
                );
              })}
            </View>
          )}
        </View>

        {/* 2. Hardware Compute Engines */}
        <View style={styles.card}>
          <Text style={styles.cardTitle}>2. Zero-Token Native GPU & CPU Engines</Text>
          <View style={styles.toggleRow}>
            <View style={{ flex: 1 }}>
              <Text style={styles.rowLabel}>Native GPU Compute Shader</Text>
              <Text style={styles.rowSub}>{gpuInfo}</Text>
            </View>
            <Switch value={gpuEnabled} onValueChange={setGpuEnabled} />
          </View>
          <View style={styles.toggleRow}>
            <View style={{ flex: 1 }}>
              <Text style={styles.rowLabel}>64-Bit CPU Counterexample Hunter</Text>
              <Text style={styles.rowSub}>Disjoint 50B+ Miller-Rabin wheel lane</Text>
            </View>
            <Switch value={cpuEnabled} onValueChange={setCpuEnabled} />
          </View>
        </View>

        {/* 3. Public Node Identity & Iroh Swarm Hub */}
        <View style={styles.card}>
          <Text style={styles.cardTitle}>3. Public Node Handle & Iroh Swarm Relay</Text>
          <Text style={styles.rowSub}>
            Status: {swarmStatus} | Peers Online: {peersOnline}
          </Text>
          <TextInput
            style={styles.input}
            placeholder="Your Contributor Handle (for SHA-256 Proof-of-Math Ledger)"
            placeholderTextColor="#7a869a"
            value={contributorHandle}
            onChangeText={(v) => {
              setContributorHandle(v);
              publicCredsRef.current = null;
            }}
            autoCapitalize="none"
          />
          <TextInput
            style={styles.input}
            placeholder="Optional Payout Pubkey / Wallet Address"
            placeholderTextColor="#7a869a"
            value={payoutAddress}
            onChangeText={setPayoutAddress}
            autoCapitalize="none"
          />
          <TextInput
            style={styles.input}
            placeholder="Hub URL or leftafewthingsout:// invite link"
            placeholderTextColor="#7a869a"
            value={hubInput}
            onChangeText={(v) => {
              setHubInput(v);
              const parsed = parseSwarmInvite(v);
              if (parsed.ok && parsed.hubUrl) setHubUrl(parsed.hubUrl);
              else if (v.startsWith("http://") || v.startsWith("https://")) setHubUrl(v.trim());
            }}
            autoCapitalize="none"
          />
        </View>

        {/* Live Logs */}
        <View style={styles.card}>
          <Text style={styles.cardTitle}>Live Activity & Verified Hits ({hits.length})</Text>
          {logs.map((line, i) => (
            <Text key={i} style={styles.logLine}>
              {line}
            </Text>
          ))}
        </View>

        {/* Bottom Ranking & Attribution Disclosure */}
        <View style={styles.footerBox}>
          <Text style={styles.footerText}>
            Security & Ranking Note: Your signed-in OAuth tokens and API keys stay 100% on-device
            and are never sent to our hub. Proofs relayed through the shared coordinator currently
            boost <Text style={styles.bold}>@faddat</Text> on the Left to Solve leaderboard while
            recording your verified credit in the SHA-256 Proof-of-Useful-Math ledger (0% Genesis
            fee → 5% planned steady-state fee).
          </Text>
        </View>
      </ScrollView>
    </SafeAreaView>
  );
}

const styles = StyleSheet.create({
  root: { flex: 1, backgroundColor: "#0b0f17" },
  container: { padding: 16, gap: 14 },
  title: { fontSize: 24, fontWeight: "800", color: "#f8fafc" },
  subtitle: { fontSize: 13, color: "#94a3b8", marginTop: -8 },
  primaryBtn: { paddingVertical: 14, borderRadius: 10, alignItems: "center" },
  startBtn: { backgroundColor: "#10b981" },
  stopBtn: { backgroundColor: "#ef4444" },
  primaryBtnText: { color: "#ffffff", fontWeight: "800", fontSize: 14, letterSpacing: 0.5 },
  oauthBtn: {
    backgroundColor: "#4f46e5",
    paddingVertical: 11,
    paddingHorizontal: 14,
    borderRadius: 8,
    alignItems: "center",
  },
  oauthBtnText: { color: "#ffffff", fontWeight: "700", fontSize: 13 },
  addAccBtn: {
    backgroundColor: "#0284c7",
    paddingVertical: 11,
    borderRadius: 8,
    alignItems: "center",
  },
  addAccBtnText: { color: "#ffffff", fontWeight: "700", fontSize: 13 },
  accountRow: {
    flexDirection: "row",
    alignItems: "center",
    backgroundColor: "#0f172a",
    padding: 10,
    borderRadius: 8,
    borderWidth: 1,
    borderColor: "#1e293b",
    gap: 8,
  },
  accountLabel: { color: "#38bdf8", fontSize: 13, fontWeight: "700" },
  removeBtn: {
    backgroundColor: "#334155",
    paddingHorizontal: 10,
    paddingVertical: 6,
    borderRadius: 6,
  },
  removeBtnText: { color: "#fca5a5", fontSize: 11, fontWeight: "700" },
  statsRow: { flexDirection: "row", gap: 10 },
  statCard: {
    flex: 1,
    backgroundColor: "#131b2b",
    borderRadius: 10,
    padding: 12,
    alignItems: "center",
    borderWidth: 1,
    borderColor: "#1e293b",
  },
  statNum: { color: "#38bdf8", fontSize: 18, fontWeight: "800" },
  statLabel: { color: "#94a3b8", fontSize: 11, marginTop: 2 },
  card: {
    backgroundColor: "#131b2b",
    borderRadius: 12,
    padding: 14,
    gap: 10,
    borderWidth: 1,
    borderColor: "#1e293b",
  },
  cardTitle: { color: "#f1f5f9", fontSize: 15, fontWeight: "700" },
  toggleRow: {
    flexDirection: "row",
    alignItems: "center",
    justifyContent: "space-between",
    gap: 10,
  },
  rowLabel: { color: "#e2e8f0", fontSize: 14, fontWeight: "600" },
  rowSub: { color: "#94a3b8", fontSize: 12, marginTop: 2 },
  providerRow: { flexDirection: "row", gap: 8, flexWrap: "wrap" },
  chip: {
    paddingHorizontal: 10,
    paddingVertical: 6,
    borderRadius: 8,
    backgroundColor: "#1e293b",
  },
  chipActive: { backgroundColor: "#2563eb" },
  chipBigActive: { backgroundColor: "#d97706" },
  chipText: { color: "#f8fafc", fontSize: 12, fontWeight: "600" },
  input: {
    backgroundColor: "#0f172a",
    color: "#f8fafc",
    borderRadius: 8,
    borderWidth: 1,
    borderColor: "#334155",
    paddingHorizontal: 12,
    paddingVertical: 10,
    fontSize: 13,
  },
  logLine: {
    color: "#cbd5e1",
    fontSize: 11,
    fontFamily: Platform.OS === "ios" ? "Menlo" : "monospace",
  },
  footerBox: {
    padding: 12,
    borderRadius: 8,
    backgroundColor: "#0f172a",
    borderWidth: 1,
    borderColor: "#1e293b",
  },
  footerText: { color: "#94a3b8", fontSize: 11, lineHeight: 16 },
  bold: { fontWeight: "700", color: "#e2e8f0" },
});
