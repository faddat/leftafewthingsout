import assert from "node:assert/strict";
import test from "node:test";
import {
  formatThroughput,
  parseSwarmInvite,
  summarizeClusterHealth,
} from "../src/swarm/ticketParser.ts";

const SAMPLE_TICKET = "nodeabcdefghijklmnopqrstuvwxyz234567";

test("parseSwarmInvite accepts a valid Iroh node or v0.40 endpoint ticket", () => {
  const result = parseSwarmInvite(`  ${SAMPLE_TICKET}  `);
  assert.equal(result.ok, true);
  if (!result.ok) return;
  assert.equal(result.kind, "iroh_ticket");
  assert.equal(result.irohTicket, SAMPLE_TICKET);

  const epTicket = "endpointadevan3tl2ahdijruu7q53fjjqp2ngohyyor6b2c47jx76yfenyy2baa";
  const epRes = parseSwarmInvite(epTicket);
  assert.equal(epRes.ok, true);
  if (!epRes.ok) return;
  assert.equal(epRes.kind, "iroh_ticket");
  assert.equal(epRes.irohTicket, epTicket);
});

test("parseSwarmInvite accepts http and https hub URLs", () => {
  const http = parseSwarmInvite("http://127.0.0.1:7420");
  assert.equal(http.ok, true);
  if (http.ok) {
    assert.equal(http.kind, "http_hub");
    assert.equal(http.hubUrl, "http://127.0.0.1:7420");
  }

  const https = parseSwarmInvite("https://hub.example.test/swarm/");
  assert.equal(https.ok, true);
  if (https.ok) {
    assert.equal(https.kind, "http_hub");
    assert.equal(https.hubUrl, "https://hub.example.test/swarm");
  }
});

test("parseSwarmInvite accepts a leftafewthingsout connect deep link", () => {
  const invite =
    "leftafewthingsout://connect?hub=" +
    encodeURIComponent("http://127.0.0.1:7420") +
    "&ticket=" +
    encodeURIComponent(SAMPLE_TICKET) +
    "&label=" +
    encodeURIComponent("lab-hub");
  const result = parseSwarmInvite(invite);
  assert.equal(result.ok, true);
  if (!result.ok) return;
  assert.equal(result.kind, "deep_link");
  assert.equal(result.hubUrl, "http://127.0.0.1:7420");
  assert.equal(result.irohTicket, SAMPLE_TICKET);
  assert.equal(result.label, "lab-hub");
});

test("parseSwarmInvite rejects empty and malformed invites", () => {
  assert.equal(parseSwarmInvite("").ok, false);
  assert.equal(parseSwarmInvite("   ").ok, false);
  assert.equal(parseSwarmInvite("node").ok, false);
  assert.equal(parseSwarmInvite("node!!!!not-base32!!!!").ok, false);
  assert.equal(parseSwarmInvite("ftp://127.0.0.1:7420").ok, false);
  assert.equal(parseSwarmInvite("http://").ok, false);
  assert.equal(parseSwarmInvite("leftafewthingsout://connect").ok, false);
  assert.equal(
    parseSwarmInvite("leftafewthingsout://join?hub=http://127.0.0.1:7420").ok,
    false
  );
  assert.equal(parseSwarmInvite("not-an-invite").ok, false);
});

test("parseSwarmInvite strictly rejects private keys and API keys", () => {
  assert.equal(parseSwarmInvite("IROH_SECRET=deadbeef").ok, false);
  assert.equal(
    parseSwarmInvite("-----BEGIN PRIVATE KEY-----\nMIIB\n-----END PRIVATE KEY-----").ok,
    false
  );
  assert.equal(
    parseSwarmInvite("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").ok,
    false
  );
  assert.equal(parseSwarmInvite("sk-abcdefghijklmnopqrstuvwxyz123456").ok, false);
  assert.equal(parseSwarmInvite("sk-ant-api03-abcdefghijklmnopqrstuvwxyz").ok, false);
  assert.equal(
    parseSwarmInvite("http://127.0.0.1:7420/?api_key=sk-abcdefghijklmnopqrstuvwxyz123456").ok,
    false
  );
  assert.equal(
    parseSwarmInvite(
      "leftafewthingsout://connect?hub=http://127.0.0.1:7420&ticket=" +
        encodeURIComponent("sk-abcdefghijklmnopqrstuvwxyz123456")
    ).ok,
    false
  );
});

test("formatThroughput scales H/s, kH/s, MH/s, and GH/s cleanly", () => {
  assert.equal(formatThroughput(0), "0 H/s");
  assert.equal(formatThroughput(42), "42 H/s");
  assert.equal(formatThroughput(12.5), "12.5 H/s");
  assert.equal(formatThroughput(1500), "1.5 kH/s");
  assert.equal(formatThroughput(2_500_000), "2.5 MH/s");
  assert.equal(formatThroughput(3_000_000_000), "3 GH/s");
  assert.equal(formatThroughput(Number.NaN), "0 H/s");
  assert.equal(formatThroughput(-10), "0 H/s");
});

test("summarizeClusterHealth reads a live /health payload", () => {
  const summary = summarizeClusterHealth({
    ok: true,
    peers_online: 3,
    leases_issued: 12,
    hits_count: 4,
    peers: { a: {}, b: {}, c: {} },
  });
  assert.deepEqual(summary, {
    nodesOnline: 3,
    leasesIssued: 12,
    hitsCount: 4,
    statusLabel: "healthy",
  });
});

test("summarizeClusterHealth is safe on malformed or empty payloads", () => {
  assert.deepEqual(summarizeClusterHealth(null), {
    nodesOnline: 0,
    leasesIssued: 0,
    hitsCount: 0,
    statusLabel: "unavailable",
  });
  assert.deepEqual(summarizeClusterHealth("nope"), {
    nodesOnline: 0,
    leasesIssued: 0,
    hitsCount: 0,
    statusLabel: "unavailable",
  });
  assert.deepEqual(summarizeClusterHealth({ ok: false, peers_online: -2, hits_count: "x" }), {
    nodesOnline: 0,
    leasesIssued: 0,
    hitsCount: 0,
    statusLabel: "offline",
  });
  assert.deepEqual(summarizeClusterHealth({ ok: true, peers: { phone: {} } }), {
    nodesOnline: 1,
    leasesIssued: 0,
    hitsCount: 0,
    statusLabel: "healthy",
  });
});
