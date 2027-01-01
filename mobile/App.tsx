import React, { useEffect, useRef, useState } from "react";
import {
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
import { runCpuSlice, type VerifiedHit } from "./src/engines/cpuHunter.ts";
import { detectGpuBackend, dispatchGpuSlice } from "./src/engines/gpuBridge.ts";
import {
  fetchNextCompactRoot,
  runLlmAttempt,
  type LlmProvider,
} from "./src/engines/llmContributor.ts";
import {
  deriveDisjointMobileCursors,
  fetchSwarmHealth,
  postHeartbeat,
  reportHitToSwarm,
} from "./src/swarm/swarmClient.ts";

export default function App() {
  const [peerId] = useState(
    () => `mobile-${Platform.OS}-${Math.random().toString(36).slice(2, 8)}`
  );
  const initialCursors = useRef(deriveDisjointMobileCursors(peerId));

  // Contribution toggles
  const [cpuEnabled, setCpuEnabled] = useState(true);
  const [gpuEnabled, setGpuEnabled] = useState(true);
  const [llmEnabled, setLlmEnabled] = useState(false);
  const [thermalThrottlePct, setThermalThrottlePct] = useState(60); // 10..85% safe cap
  const [running, setRunning] = useState(false);

  // Swarm connection (connects to Iroh dumbpipe bridge or LAN cluster hub)
  const [hubUrl, setHubUrl] = useState("http://127.0.0.1:7420");
  const [swarmStatus, setSwarmStatus] = useState("Disconnected");
  const [peersOnline, setPeersOnline] = useState(0);

  // BYOK LLM configuration (stored strictly in local device memory; NEVER sent to hub!)
  const [provider, setProvider] = useState<LlmProvider>("anthropic");
  const [apiKey, setApiKey] = useState("");
  const [modelId, setModelId] = useState("claude-sonnet-4-6");
  const [customBaseUrl, setCustomBaseUrl] = useState("https://api.openai.com/v1");

  // Live telemetry
  const [gpuInfo, setGpuInfo] = useState("Detecting GPU...");
  const [cpuTested, setCpuTested] = useState(0);
  const [gpuTested, setGpuTested] = useState(0);
  const [llmDrafted, setLlmDrafted] = useState(0);
  const [llmTokens, setLlmTokens] = useState(0);
  const [hits, setHits] = useState<VerifiedHit[]>([]);
  const [logs, setLogs] = useState<string[]>([
    "Ready. Toggle CPU, GPU, and/or BYOK LLM and tap Start Contributing.",
  ]);

  const cursor1 = useRef<bigint>(initialCursors.current.startA000215);
  const cursor2 = useRef<bigint>(initialCursors.current.startA085053);
  const skippedRoots = useRef<Set<string>>(new Set());
  const runningRef = useRef(false);
  runningRef.current = running;

  const appendLog = (msg: string) => {
    const ts = new Date().toLocaleTimeString();
    setLogs((prev) => [`[${ts}] ${msg}`, ...prev].slice(0, 40));
  };

  useEffect(() => {
    detectGpuBackend().then((g) => setGpuInfo(`${g.backend}: ${g.deviceName}`));
  }, []);

  // Main thermal-safe CPU + GPU + LLM contribution loop
  useEffect(() => {
    if (!running) return;
    let cancelled = false;

    const loopCpuGpu = async () => {
      while (!cancelled && runningRef.current) {
        const sleepMs = Math.max(40, Math.round((100 - Math.min(85, thermalThrottlePct)) * 8));

        if (cpuEnabled) {
          const res = runCpuSlice(cursor1.current, cursor2.current, 128);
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
          const gRes = await dispatchGpuSlice(cursor1.current, cursor2.current, 32768);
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

    const loopLlm = async () => {
      while (!cancelled && runningRef.current) {
        if (!llmEnabled || !apiKey.trim()) {
          await new Promise((r) => setTimeout(r, 3000));
          continue;
        }
        appendLog("LLM: Fetching next HTTP-HEAD-verified open compact root...");
        const prob = await fetchNextCompactRoot(skippedRoots.current);
        if (!prob) {
          appendLog("LLM: No new compact root right now; retrying in 20s.");
          await new Promise((r) => setTimeout(r, 20000));
          continue;
        }
        skippedRoots.current.add(prob.id);
        appendLog(`LLM (${provider}/${modelId}): Screening ${prob.id} (${prob.liquidPoints} pts)...`);
        const res = await runLlmAttempt(
          { provider, apiKey: apiKey.trim(), model: modelId.trim(), baseUrl: customBaseUrl.trim() },
          prob
        );
        setLlmTokens((t) => t + res.tokensUsed);
        appendLog(res.summary);
        if (res.status === "drafted" && res.leanProof) {
          setLlmDrafted((d) => d + 1);
          reportHitToSwarm(hubUrl, peerId, {
            problemId: res.problemId,
            liquidPoints: res.liquidPoints,
            leanProof: res.leanProof,
            engine: "llm",
          }).catch(() => {});
        }
        await new Promise((r) => setTimeout(r, 2000));
      }
    };

    const loopHeartbeat = async () => {
      while (!cancelled && runningRef.current) {
        try {
          await postHeartbeat(hubUrl, {
            peer: peerId,
            os: Platform.OS,
            gpu: gpuInfo,
            cpu_enabled: cpuEnabled,
            gpu_enabled: gpuEnabled,
            llm_enabled: llmEnabled,
            cpu_tested: cpuTested,
            gpu_tested: gpuTested,
            llm_drafted: llmDrafted,
          });
          const health = await fetchSwarmHealth(hubUrl);
          setPeersOnline(health.peersOnline);
          setSwarmStatus(`Connected (${health.hubHost || "Iroh Hub"})`);
        } catch {
          setSwarmStatus("Local-only (Hub unreachable)");
        }
        await new Promise((r) => setTimeout(r, 15000));
      }
    };

    loopCpuGpu();
    loopLlm();
    loopHeartbeat();

    return () => {
      cancelled = true;
    };
  }, [running, cpuEnabled, gpuEnabled, llmEnabled, thermalThrottlePct, hubUrl, provider, apiKey, modelId, customBaseUrl]);

  return (
    <SafeAreaView style={styles.root}>
      <StatusBar style="light" />
      <ScrollView contentContainerStyle={styles.container}>
        <Text style={styles.title}>LeftAFewThingsOut Mobile</Text>
        <Text style={styles.subtitle}>
          Android & iOS Contributor — CPU + Metal/GLES GPU + BYOK LLM
        </Text>

        <View style={styles.noticeBox}>
          <Text style={styles.noticeTitle}>Attribution / Credit Notice</Text>
          <Text style={styles.noticeText}>
            For now, accepted proofs routed through the shared Iroh swarm coordinator appear under{" "}
            <Text style={styles.bold}>@faddat</Text> on Left to Solve. Your LLM API key stays
            strictly on-device and is never sent to the swarm hub.
          </Text>
        </View>

        {/* Master Start/Stop */}
        <TouchableOpacity
          style={[styles.primaryBtn, running ? styles.stopBtn : styles.startBtn]}
          onPress={() => {
            setRunning((r) => !r);
            appendLog(running ? "Paused all mobile engines." : "Started mobile contribution engines!");
          }}
        >
          <Text style={styles.primaryBtnText}>
            {running ? "STOP CONTRIBUTING" : "START CONTRIBUTING"}
          </Text>
        </TouchableOpacity>

        {/* Live Telemetry Cards */}
        <View style={styles.statsRow}>
          <View style={styles.statCard}>
            <Text style={styles.statNum}>{cpuTested.toLocaleString()}</Text>
            <Text style={styles.statLabel}>CPU Probes</Text>
          </View>
          <View style={styles.statCard}>
            <Text style={styles.statNum}>{gpuTested.toLocaleString()}</Text>
            <Text style={styles.statLabel}>GPU Probes</Text>
          </View>
          <View style={styles.statCard}>
            <Text style={styles.statNum}>{llmDrafted}</Text>
            <Text style={styles.statLabel}>LLM Proofs</Text>
          </View>
        </View>

        {/* Engine Toggles */}
        <View style={styles.card}>
          <Text style={styles.cardTitle}>1. Hardware Compute Engines (0 LLM Tokens)</Text>
          <View style={styles.toggleRow}>
            <View style={{ flex: 1 }}>
              <Text style={styles.rowLabel}>CPU Counterexample Hunter</Text>
              <Text style={styles.rowSub}>64-bit deterministic Miller-Rabin (disjoint 50B+ lane)</Text>
            </View>
            <Switch value={cpuEnabled} onValueChange={setCpuEnabled} />
          </View>

          <View style={styles.toggleRow}>
            <View style={{ flex: 1 }}>
              <Text style={styles.rowLabel}>Native GPU Compute Shader</Text>
              <Text style={styles.rowSub}>{gpuInfo}</Text>
            </View>
            <Switch value={gpuEnabled} onValueChange={setGpuEnabled} />
          </View>

          <View style={styles.toggleRow}>
            <Text style={styles.rowLabel}>Thermal Cap: {thermalThrottlePct}%</Text>
            <View style={{ flexDirection: "row", gap: 8 }}>
              {[25, 50, 75, 85].map((v) => (
                <TouchableOpacity
                  key={v}
                  style={[styles.chip, thermalThrottlePct === v && styles.chipActive]}
                  onPress={() => setThermalThrottlePct(v)}
                >
                  <Text style={styles.chipText}>{v}%</Text>
                </TouchableOpacity>
              ))}
            </View>
          </View>
        </View>

        {/* BYOK LLM Contributor */}
        <View style={styles.card}>
          <View style={styles.toggleRow}>
            <View style={{ flex: 1 }}>
              <Text style={styles.cardTitle}>2. BYOK LLM Theorem Prover</Text>
              <Text style={styles.rowSub}>
                Tokens used: {llmTokens.toLocaleString()} | API key stays strictly on-device
              </Text>
            </View>
            <Switch value={llmEnabled} onValueChange={setLlmEnabled} />
          </View>

          <View style={styles.providerRow}>
            {(["anthropic", "gemini", "openai-compat"] as LlmProvider[]).map((p) => (
              <TouchableOpacity
                key={p}
                style={[styles.chip, provider === p && styles.chipActive]}
                onPress={() => {
                  setProvider(p);
                  if (p === "anthropic") setModelId("claude-sonnet-4-6");
                  else if (p === "gemini") setModelId("gemini-2.5-pro");
                  else setModelId("gpt-4.1");
                }}
              >
                <Text style={styles.chipText}>{p}</Text>
              </TouchableOpacity>
            ))}
          </View>

          <TextInput
            style={styles.input}
            placeholder="Model ID (e.g. claude-sonnet-4-6 / gemini-2.5-pro)"
            placeholderTextColor="#7a869a"
            value={modelId}
            onChangeText={setModelId}
            autoCapitalize="none"
          />
          <TextInput
            style={styles.input}
            placeholder="Your API Key (never leaves device except to provider)"
            placeholderTextColor="#7a869a"
            value={apiKey}
            onChangeText={setApiKey}
            secureTextEntry
            autoCapitalize="none"
          />
          {provider === "openai-compat" && (
            <TextInput
              style={styles.input}
              placeholder="Base URL (e.g. https://integrate.api.nvidia.com/v1)"
              placeholderTextColor="#7a869a"
              value={customBaseUrl}
              onChangeText={setCustomBaseUrl}
              autoCapitalize="none"
            />
          )}
        </View>

        {/* Iroh / Swarm Hub Connection */}
        <View style={styles.card}>
          <Text style={styles.cardTitle}>3. Iroh / Swarm Hub Bridge</Text>
          <Text style={styles.rowSub}>
            Peer: {peerId} | Status: {swarmStatus} | Online Peers: {peersOnline}
          </Text>
          <TextInput
            style={styles.input}
            placeholder="Hub URL (e.g. http://192.168.18.214:7420 or Iroh tunnel)"
            placeholderTextColor="#7a869a"
            value={hubUrl}
            onChangeText={setHubUrl}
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
      </ScrollView>
    </SafeAreaView>
  );
}

const styles = StyleSheet.create({
  root: { flex: 1, backgroundColor: "#0b0f17" },
  container: { padding: 16, gap: 14 },
  title: { fontSize: 24, fontWeight: "800", color: "#f8fafc" },
  subtitle: { fontSize: 13, color: "#94a3b8", marginTop: -8 },
  noticeBox: {
    backgroundColor: "#1e293b",
    borderLeftWidth: 4,
    borderLeftColor: "#f59e0b",
    padding: 12,
    borderRadius: 8,
  },
  noticeTitle: { color: "#fbbf24", fontWeight: "700", fontSize: 13, marginBottom: 4 },
  noticeText: { color: "#e2e8f0", fontSize: 12, lineHeight: 17 },
  bold: { fontWeight: "700", color: "#ffffff" },
  primaryBtn: { paddingVertical: 14, borderRadius: 10, alignItems: "center" },
  startBtn: { backgroundColor: "#10b981" },
  stopBtn: { backgroundColor: "#ef4444" },
  primaryBtnText: { color: "#ffffff", fontWeight: "800", fontSize: 15, letterSpacing: 0.5 },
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
  logLine: { color: "#cbd5e1", fontSize: 11, fontFamily: Platform.OS === "ios" ? "Menlo" : "monospace" },
});
