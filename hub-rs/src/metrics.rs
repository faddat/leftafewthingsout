use std::{
    fmt::Write as _,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

pub(crate) struct Metrics {
    started_at: Instant,
    requests_total: AtomicU64,
    responses_2xx: AtomicU64,
    responses_4xx: AtomicU64,
    responses_5xx: AtomicU64,
    rate_limited_total: AtomicU64,
    queue_overloaded_total: AtomicU64,
    auth_failures_total: AtomicU64,
}

#[derive(Clone, Debug)]
pub(crate) struct HubMetricsSnapshot {
    pub(crate) peers_online: usize,
    pub(crate) peers_stale: usize,
    pub(crate) public_nodes_registered: usize,
    pub(crate) public_nodes_online: usize,
    pub(crate) public_queue_depth: usize,
    pub(crate) public_leases_active: usize,
    pub(crate) pending_verifications: usize,
    pub(crate) ledger_length: usize,
    pub(crate) ledger_integrity_ok: bool,
    pub(crate) leases_issued: i64,
    pub(crate) hits_count: usize,
    pub(crate) protocol_fee_bps: i64,
    pub(crate) verified_proofs: i64,
    pub(crate) protocol_fee_points: f64,
}

impl Metrics {
    pub(crate) fn new() -> Self {
        Self {
            started_at: Instant::now(),
            requests_total: AtomicU64::new(0),
            responses_2xx: AtomicU64::new(0),
            responses_4xx: AtomicU64::new(0),
            responses_5xx: AtomicU64::new(0),
            rate_limited_total: AtomicU64::new(0),
            queue_overloaded_total: AtomicU64::new(0),
            auth_failures_total: AtomicU64::new(0),
        }
    }

    pub(crate) fn record_response(&self, status: u16) {
        self.requests_total.fetch_add(1, Ordering::Relaxed);
        match status {
            200..=299 => {
                self.responses_2xx.fetch_add(1, Ordering::Relaxed);
            }
            400..=499 => {
                self.responses_4xx.fetch_add(1, Ordering::Relaxed);
                if status == 401 || status == 403 {
                    self.auth_failures_total.fetch_add(1, Ordering::Relaxed);
                }
            }
            500..=599 => {
                self.responses_5xx.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
    }

    pub(crate) fn record_rate_limited(&self) {
        self.rate_limited_total.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_queue_overloaded(&self) {
        self.queue_overloaded_total.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn render(&self, snap: &HubMetricsSnapshot) -> String {
        let mut out = String::with_capacity(2048);
        let uptime = self.started_at.elapsed().as_secs();
        let req_total = self.requests_total.load(Ordering::Relaxed);
        let r2 = self.responses_2xx.load(Ordering::Relaxed);
        let r4 = self.responses_4xx.load(Ordering::Relaxed);
        let r5 = self.responses_5xx.load(Ordering::Relaxed);
        let rl = self.rate_limited_total.load(Ordering::Relaxed);
        let ov = self.queue_overloaded_total.load(Ordering::Relaxed);
        let af = self.auth_failures_total.load(Ordering::Relaxed);
        let integrity = if snap.ledger_integrity_ok { 1 } else { 0 };

        let _ = writeln!(out, "# HELP lafto_hub_up Whether the LeftAFewThingsOut hub is up.");
        let _ = writeln!(out, "# TYPE lafto_hub_up gauge");
        let _ = writeln!(out, "lafto_hub_up 1");

        let _ = writeln!(out, "# HELP lafto_hub_uptime_seconds Hub process uptime in seconds.");
        let _ = writeln!(out, "# TYPE lafto_hub_uptime_seconds gauge");
        let _ = writeln!(out, "lafto_hub_uptime_seconds {uptime}");

        let _ = writeln!(out, "# HELP lafto_hub_requests_total Total HTTP requests handled.");
        let _ = writeln!(out, "# TYPE lafto_hub_requests_total counter");
        let _ = writeln!(out, "lafto_hub_requests_total {req_total}");

        let _ = writeln!(
            out,
            "# HELP lafto_hub_http_responses_total HTTP responses partitioned by status class."
        );
        let _ = writeln!(out, "# TYPE lafto_hub_http_responses_total counter");
        let _ = writeln!(out, "lafto_hub_http_responses_total{{class=\"2xx\"}} {r2}");
        let _ = writeln!(out, "lafto_hub_http_responses_total{{class=\"4xx\"}} {r4}");
        let _ = writeln!(out, "lafto_hub_http_responses_total{{class=\"5xx\"}} {r5}");

        let _ = writeln!(
            out,
            "# HELP lafto_hub_rate_limited_total Total requests rejected with HTTP 429."
        );
        let _ = writeln!(out, "# TYPE lafto_hub_rate_limited_total counter");
        let _ = writeln!(out, "lafto_hub_rate_limited_total {rl}");

        let _ = writeln!(
            out,
            "# HELP lafto_hub_queue_overloaded_total Total requests rejected with HTTP 503 due to worker queue saturation."
        );
        let _ = writeln!(out, "# TYPE lafto_hub_queue_overloaded_total counter");
        let _ = writeln!(out, "lafto_hub_queue_overloaded_total {ov}");

        let _ = writeln!(
            out,
            "# HELP lafto_hub_auth_failures_total Total HTTP 401/403 authentication failures."
        );
        let _ = writeln!(out, "# TYPE lafto_hub_auth_failures_total counter");
        let _ = writeln!(out, "lafto_hub_auth_failures_total {af}");

        let _ = writeln!(out, "# HELP lafto_hub_peers_online Active private peers seen within 300s.");
        let _ = writeln!(out, "# TYPE lafto_hub_peers_online gauge");
        let _ = writeln!(out, "lafto_hub_peers_online {}", snap.peers_online);

        let _ = writeln!(out, "# HELP lafto_hub_peers_stale Private peers not seen within 300s.");
        let _ = writeln!(out, "# TYPE lafto_hub_peers_stale gauge");
        let _ = writeln!(out, "lafto_hub_peers_stale {}", snap.peers_stale);

        let _ = writeln!(
            out,
            "# HELP lafto_hub_public_nodes_registered Registered public contributor nodes."
        );
        let _ = writeln!(out, "# TYPE lafto_hub_public_nodes_registered gauge");
        let _ = writeln!(
            out,
            "lafto_hub_public_nodes_registered {}",
            snap.public_nodes_registered
        );

        let _ = writeln!(
            out,
            "# HELP lafto_hub_public_nodes_online Active public nodes seen within 900s."
        );
        let _ = writeln!(out, "# TYPE lafto_hub_public_nodes_online gauge");
        let _ = writeln!(
            out,
            "lafto_hub_public_nodes_online {}",
            snap.public_nodes_online
        );

        let _ = writeln!(
            out,
            "# HELP lafto_hub_public_queue_depth Problems currently in the public queue."
        );
        let _ = writeln!(out, "# TYPE lafto_hub_public_queue_depth gauge");
        let _ = writeln!(
            out,
            "lafto_hub_public_queue_depth {}",
            snap.public_queue_depth
        );

        let _ = writeln!(
            out,
            "# HELP lafto_hub_public_leases_active Currently active public problem leases."
        );
        let _ = writeln!(out, "# TYPE lafto_hub_public_leases_active gauge");
        let _ = writeln!(
            out,
            "lafto_hub_public_leases_active {}",
            snap.public_leases_active
        );

        let _ = writeln!(
            out,
            "# HELP lafto_hub_pending_verifications Public proof submissions queued for verification."
        );
        let _ = writeln!(out, "# TYPE lafto_hub_pending_verifications gauge");
        let _ = writeln!(
            out,
            "lafto_hub_pending_verifications {}",
            snap.pending_verifications
        );

        let _ = writeln!(
            out,
            "# HELP lafto_hub_ledger_length Number of entries in the SHA-256 hash-chained ledger."
        );
        let _ = writeln!(out, "# TYPE lafto_hub_ledger_length counter");
        let _ = writeln!(out, "lafto_hub_ledger_length {}", snap.ledger_length);

        let _ = writeln!(
            out,
            "# HELP lafto_hub_ledger_integrity_ok Whether the startup ledger hash-chain check succeeded (1=ok, 0=broken)."
        );
        let _ = writeln!(out, "# TYPE lafto_hub_ledger_integrity_ok gauge");
        let _ = writeln!(out, "lafto_hub_ledger_integrity_ok {integrity}");

        let _ = writeln!(
            out,
            "# HELP lafto_hub_leases_issued_total Total numerical work leases issued."
        );
        let _ = writeln!(out, "# TYPE lafto_hub_leases_issued_total counter");
        let _ = writeln!(out, "lafto_hub_leases_issued_total {}", snap.leases_issued);

        let _ = writeln!(
            out,
            "# HELP lafto_hub_hits_total Total numerical cluster hits recorded."
        );
        let _ = writeln!(out, "# TYPE lafto_hub_hits_total counter");
        let _ = writeln!(out, "lafto_hub_hits_total {}", snap.hits_count);

        let _ = writeln!(
            out,
            "# HELP lafto_hub_protocol_fee_bps Current protocol fee in basis points."
        );
        let _ = writeln!(out, "# TYPE lafto_hub_protocol_fee_bps gauge");
        let _ = writeln!(out, "lafto_hub_protocol_fee_bps {}", snap.protocol_fee_bps);

        let _ = writeln!(
            out,
            "# HELP lafto_hub_verified_proofs_total Total verified proof settlements."
        );
        let _ = writeln!(out, "# TYPE lafto_hub_verified_proofs_total counter");
        let _ = writeln!(
            out,
            "lafto_hub_verified_proofs_total {}",
            snap.verified_proofs
        );

        let _ = writeln!(
            out,
            "# HELP lafto_hub_protocol_fee_points_total Cumulative protocol fee points credited to @faddat."
        );
        let _ = writeln!(out, "# TYPE lafto_hub_protocol_fee_points_total counter");
        let _ = writeln!(
            out,
            "lafto_hub_protocol_fee_points_total {:.4}",
            snap.protocol_fee_points
        );

        out
    }
}
