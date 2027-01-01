#!/usr/bin/env python3
"""End-to-end unit tests for Public Contributor Node Protocol v3 & SHA-256 Proof-of-Math Ledger."""
import http.server
import json
import os
import pathlib
import tempfile
import threading
import unittest
import urllib.error
import urllib.request

# Point hub data dir to an isolated temporary directory BEFORE importing iroh_cluster_hub
_TMP = tempfile.TemporaryDirectory()
os.environ["IROH_HUB_DATA_DIR"] = _TMP.name
os.environ["IROH_COORDINATOR_SECRET_FILE"] = str(pathlib.Path(_TMP.name) / "coord_secret.txt")
os.environ["IROH_COORDINATOR_SECRET"] = "test-coordinator-secret-xyz"

import sys
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent.parent))
import iroh_cluster_hub as hub


def req_json(base: str, path: str, method="GET", payload=None, headers=None):
    hdrs = {"Content-Type": "application/json"}
    if headers:
        hdrs.update(headers)
    data = json.dumps(payload).encode("utf-8") if payload is not None else None
    r = urllib.request.Request(f"{base}{path}", data=data, headers=hdrs, method=method)
    try:
        with urllib.request.urlopen(r, timeout=10) as resp:
            return resp.status, json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as e:
        return e.code, json.loads(e.read().decode("utf-8"))


class TestPublicNodeProtocol(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        hub.STATE["coordinator_secret"] = "test-coordinator-secret-xyz"
        hub.STATE["protocol_economics"]["current_fee_bps"] = 500  # 5.00% fee test
        cls.srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), hub.HubHandler)
        cls.port = cls.srv.server_address[1]
        cls.base = f"http://127.0.0.1:{cls.port}"
        cls.t = threading.Thread(target=cls.srv.serve_forever, daemon=True)
        cls.t.start()

    @classmethod
    def tearDownClass(cls):
        cls.srv.shutdown()
        cls.srv.server_close()
        _TMP.cleanup()

    def test_full_public_node_lifecycle_and_hash_chain(self):
        coord_hdr = {"X-Coordinator-Secret": "test-coordinator-secret-xyz"}

        # 1. Coordinator syncs 2 curated fresh roots to the public pool
        code, resp = req_json(
            self.base,
            "/public/queue/sync",
            "POST",
            {
                "problems": [
                    {"id": "mo-87037-c2", "liquid_points": 46, "code_lines": 14, "commit_date": "2027-01-01T17:34:59Z"},
                    {"id": "oeis-a253632-c2", "liquid_points": 46, "code_lines": 13, "commit_date": "2027-01-01T17:34:59Z"},
                ]
            },
            headers=coord_hdr,
        )
        self.assertEqual(code, 200)
        self.assertEqual(resp["synced"], 2)

        # 2. Two external BYO-LLM users register as public nodes
        c1, n1 = req_json(
            self.base,
            "/public/register",
            "POST",
            {"handle": "alice_math", "payout_address": "ed25519:alice_pub_01", "llm_provider": "byo-anthropic"},
        )
        c2, n2 = req_json(
            self.base,
            "/public/register",
            "POST",
            {"handle": "bob_prover", "payout_address": "ed25519:bob_pub_02", "llm_provider": "byo-gemini"},
        )
        self.assertEqual(c1, 200)
        self.assertEqual(c2, 200)
        self.assertTrue(n1["node_token"].startswith("lafto_"))

        # 3. Disjoint atomic leasing: Alice & Bob must receive DIFFERENT problems
        _, l1 = req_json(self.base, "/public/lease", "POST", {"node_id": n1["node_id"]}, {"Authorization": f"Bearer {n1['node_token']}"})
        _, l2 = req_json(self.base, "/public/lease", "POST", {"node_id": n2["node_id"]}, {"Authorization": f"Bearer {n2['node_token']}"})
        self.assertTrue(l1["ok"] and l2["ok"])
        self.assertNotEqual(l1["problem"]["id"], l2["problem"]["id"])

        # 4. Anti-cheat gate: proof containing `sorry` MUST be rejected at edge
        c_bad, bad = req_json(
            self.base,
            "/public/submit",
            "POST",
            {"node_id": n1["node_id"], "problem_id": l1["problem"]["id"], "lean_code": "theorem foo : True := by sorry\n"},
            {"Authorization": f"Bearer {n1['node_token']}"},
        )
        self.assertEqual(c_bad, 400)
        self.assertEqual(bad["error"], "forbidden_sorry")

        # 5. Alice submits a genuine clean Lean proof
        c_sub, sub = req_json(
            self.base,
            "/public/submit",
            "POST",
            {
                "node_id": n1["node_id"],
                "problem_id": l1["problem"]["id"],
                "lean_code": "import Mathlib\ntheorem mo_87037_c2 : 1 + 1 = 2 := by decide\n",
                "llm_model": "claude-sonnet-4-5",
            },
            {"Authorization": f"Bearer {n1['node_token']}"},
        )
        self.assertEqual(c_sub, 200)
        self.assertEqual(sub["status"], "queued_for_verify")
        self.assertEqual(sub["protocol_fee_bps"], 500)

        # 6. Public callers cannot settle or read raw code without coordinator secret
        c_unauth, _ = req_json(self.base, "/public/settle", "POST", {"submission_id": sub["submission_id"], "status": "verified_submitted"})
        self.assertEqual(c_unauth, 403)

        # 7. Coordinator settles verified proof -> 5% (500 bps) fee = 2.3 pts, Alice net = 43.7 pts
        c_set, settled = req_json(
            self.base,
            "/public/settle",
            "POST",
            {
                "submission_id": sub["submission_id"],
                "status": "verified_submitted",
                "liquid_points": 46,
                "lts_receipt_seq": 212999,
            },
            headers=coord_hdr,
        )
        self.assertEqual(c_set, 200)
        self.assertAlmostEqual(settled["protocol_fee_points"], 2.3)
        self.assertAlmostEqual(settled["net_contributor_credit"], 43.7)

        # 8. Verify SHA-256 hash-chained Proof-of-Useful-Math ledger & leaderboard
        c_led, led = req_json(self.base, "/public/ledger?verify=1")
        self.assertEqual(c_led, 200)
        self.assertTrue(led["integrity"]["valid"])
        self.assertGreaterEqual(led["ledger_length"], 4)

        c_lb, lb = req_json(self.base, "/public/leaderboard")
        self.assertEqual(c_lb, 200)
        self.assertEqual(lb["leaderboard"][0]["handle"], "alice_math")
        self.assertAlmostEqual(lb["leaderboard"][0]["net_contributor_credit"], 43.7)
        self.assertEqual(lb["leaderboard"][0]["last_receipt_seq"], 212999)


if __name__ == "__main__":
    unittest.main()
