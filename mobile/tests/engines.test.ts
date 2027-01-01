import assert from "node:assert/strict";
import test from "node:test";
import {
  checkA000215,
  checkA085053,
  isPrime64,
  runCpuSlice,
} from "../src/engines/cpuHunter.ts";
import { extractLeanCode, hasSorryBeforeMain } from "../src/engines/llmContributor.ts";
import { deriveDisjointMobileCursors } from "../src/swarm/swarmClient.ts";

test("isPrime64 matches known primes and composites including Carmichael numbers", () => {
  assert.equal(isPrime64(0n), false);
  assert.equal(isPrime64(1n), false);
  assert.equal(isPrime64(2n), true);
  assert.equal(isPrime64(3n), true);
  assert.equal(isPrime64(561n), false); // Carmichael number
  assert.equal(isPrime64(341550071728321n), false); // strong pseudoprime to 7 small bases
  assert.equal(isPrime64(2305843009213693951n), true); // Mersenne prime M_61
});

test("checkA000215 skips Fermat numbers and rejects normal composites", () => {
  assert.equal(checkA000215(5n), false);
  assert.equal(checkA000215(17n), false);
  assert.equal(checkA000215(257n), false);
  assert.equal(checkA000215(65537n), false);
  assert.equal(checkA000215(101n), false);
});

test("checkA085053 has zero false hits on small n >= 2", () => {
  for (let n = 2n; n <= 200n; n++) {
    assert.equal(checkA085053(n), false, `Unexpected false hit at n=${n}`);
  }
});

test("runCpuSlice advances disjoint cursors cleanly", () => {
  const res = runCpuSlice(50_000_000_001n, 50_000_000_000n, 32);
  assert.equal(res.tested, 64);
  assert.equal(res.cursorA000215, 50_000_000_065n);
  assert.equal(res.cursorA085053, 50_000_000_032n);
  assert.equal(res.hits.length, 0);
});

test("hasSorryBeforeMain and extractLeanCode enforce integrity guardrails", () => {
  assert.equal(hasSorryBeforeMain("def bad := sorry\ntheorem main : True := by sorry"), true);
  assert.equal(hasSorryBeforeMain("theorem main : True := by sorry"), false);
  assert.equal(extractLeanCode("SKIP_OPEN_CONJECTURE"), null);
  assert.equal(
    extractLeanCode("```lean\ntheorem main : True := by sorry\n```"),
    null
  );
  assert.equal(
    extractLeanCode("```lean\ntheorem main : True := by trivial\n```"),
    "theorem main : True := by trivial"
  );
});

test("deriveDisjointMobileCursors assigns deterministic 50B+ lanes", () => {
  const a = deriveDisjointMobileCursors("mobile-ios-abc123");
  const b = deriveDisjointMobileCursors("mobile-android-xyz789");
  assert.ok(a.startA000215 >= 50_000_000_001n);
  assert.ok((a.startA000215 & 1n) === 1n);
  assert.notEqual(a.startA085053, b.startA085053);
});
