//! Protocol fee split — 10% of every verified proof's liquid points goes to the coordinator
//! account (`faddat`); the contributor is credited the remaining 90%.
//!
//! The hub (`hub-rs/src/main.rs`, `/public/settle`) is the source of truth and applies the same
//! formula at settlement. This module mirrors it so the app can show the split *before*
//! submitting and so both sides are pinned by the same tests.

pub const FEE_BPS: u64 = 1_000; // 10.00%
/// Hard cap enforced by the hub and `lafto-protocol` (25.00%).
pub const MAX_FEE_BPS: u64 = 2_500;
/// Handle the fee is credited to on Left to Solve (the coordinator's sole-signer account).
pub const FEE_RECIPIENT_HANDLE: &str = "@faddat";
/// Account label recorded in ledger entries (`fee_recipient_account`).
pub const FEE_RECIPIENT_ACCOUNT: &str = "faddat";

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub struct FeeSplit {
    pub gross_points: f64,
    pub fee_bps: u64,
    pub fee_points: f64,
    pub net_contributor_credit: f64,
    pub fee_recipient_handle: &'static str,
    pub fee_recipient_account: &'static str,
}

/// Round to 4 decimals exactly like the hub (Python `round(x, 4)` / Rust `round_ties_even`).
fn round4(x: f64) -> f64 {
    (x * 10_000.0).round_ties_even() / 10_000.0
}

/// `fee = gross * bps / 10_000`, `net = gross - fee`. Negative gross is clamped to zero so a
/// rejected settlement can never mint credit.
pub fn split(gross_points: f64, fee_bps: u64) -> FeeSplit {
    let gross = if gross_points.is_finite() && gross_points > 0.0 { gross_points } else { 0.0 };
    let clamped_bps = fee_bps.min(MAX_FEE_BPS);
    let fee = round4(gross * clamped_bps as f64 / 10_000.0);
    FeeSplit {
        gross_points: gross,
        fee_bps: clamped_bps,
        fee_points: fee,
        net_contributor_credit: round4(gross - fee),
        fee_recipient_handle: FEE_RECIPIENT_HANDLE,
        fee_recipient_account: FEE_RECIPIENT_ACCOUNT,
    }
}

/// Current schedule as advertised to the UI.
pub fn schedule() -> FeeSplit {
    split(46.0, FEE_BPS)
}

/// "10% (1000 bps) → @faddat (faddat); contributor keeps 90%"
pub fn schedule_desc() -> String {
    format!("{}% ({} bps) → {} ({}); contributor keeps {:.0}%", FEE_BPS as f64 / 100.0, FEE_BPS, FEE_RECIPIENT_HANDLE, FEE_RECIPIENT_ACCOUNT, 100.0 - FEE_BPS as f64 / 100.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ten_percent_of_a_46_point_root() {
        let s = split(46.0, FEE_BPS);
        assert_eq!(s.fee_points, 4.6);
        assert_eq!(s.net_contributor_credit, 41.4);
        assert_eq!(s.fee_recipient_handle, "@faddat");
        assert_eq!(s.fee_recipient_account, "faddat");
    }

    #[test]
    fn matches_hub_settlement_vectors() {
        // mirrors tests/test_public_nodes.py's former 5% vector and the new 10% one
        assert_eq!(split(46.0, 500).fee_points, 2.3);
        assert_eq!(split(46.0, 1_000).fee_points, 4.6);
        assert_eq!(split(100.0, 1_000).net_contributor_credit, 90.0);
        assert_eq!(split(28.0, 1_000).fee_points, 2.8);
        assert_eq!(split(123.4567, 1_000).fee_points, 12.3457);
    }

    #[test]
    fn genesis_and_edge_cases() {
        assert_eq!(split(46.0, 0).fee_points, 0.0);
        assert_eq!(split(0.0, FEE_BPS).net_contributor_credit, 0.0);
        assert_eq!(split(-5.0, FEE_BPS).fee_points, 0.0);
        assert_eq!(split(f64::NAN, FEE_BPS).net_contributor_credit, 0.0);
        // hub clamps to 2500 bps
        assert_eq!(split(100.0, 99_999).fee_bps, 2_500);
        assert_eq!(split(100.0, 99_999).fee_points, 25.0);
    }

    #[test]
    fn ties_to_even_rounding_vectors_match_hub_and_protocol() {
        // Exact dyadic IEEE-754 half-steps at the 4th decimal place (k/32 * 10_000 = 312.5 * k),
        // matching `lafto_protocol::fees::round4` (`(v * 10_000.0).round_ties_even() / 10_000.0`).
        assert_eq!(round4(1.0 / 32.0), 0.0312); // 312.5 -> 312 (even)
        assert_eq!(round4(3.0 / 32.0), 0.0938); // 937.5 -> 938 (even)
        assert_eq!(round4(5.0 / 32.0), 0.1562); // 1562.5 -> 1562 (even)
        assert_eq!(round4(7.0 / 32.0), 0.2188); // 2187.5 -> 2188 (even)
        assert_eq!(round4(9.0 / 32.0), 0.2812); // 2812.5 -> 2812 (even)
        assert_eq!(round4(11.0 / 32.0), 0.3438); // 3437.5 -> 3438 (even)

        // Exact split vectors exercising ties-to-even at 1000 bps and 2500 bps, plus hub-rs / lafto-protocol vectors.
        let vectors: &[(f64, u64, u64, f64, f64)] = &[
            // Default 10% (1000 bps): exact dyadic midpoints at 4th decimal place
            (0.3125, FEE_BPS, 1_000, 0.0312, 0.2813),
            (0.9375, FEE_BPS, 1_000, 0.0938, 0.8437),
            (1.5625, FEE_BPS, 1_000, 0.1562, 1.4063),
            (2.1875, FEE_BPS, 1_000, 0.2188, 1.9687),
            // Max cap 25% (2500 bps): exact dyadic midpoints at 4th decimal place
            (0.125, MAX_FEE_BPS, 2_500, 0.0312, 0.0938),
            (0.375, MAX_FEE_BPS, 2_500, 0.0938, 0.2812),
            (0.625, MAX_FEE_BPS, 2_500, 0.1562, 0.4688),
            (0.875, MAX_FEE_BPS, 2_500, 0.2188, 0.6562),
            // Canonical hub-rs and lafto-protocol vectors
            (46.0, FEE_BPS, 1_000, 4.6, 41.4),
            (46.0, 500, 500, 2.3, 43.7),
            (100.0, FEE_BPS, 1_000, 10.0, 90.0),
            (28.0, FEE_BPS, 1_000, 2.8, 25.2),
            (75.5, 0, 0, 0.0, 75.5),
            (123.4567, FEE_BPS, 1_000, 12.3457, 111.111),
            (123.4567, 9_999, MAX_FEE_BPS, 30.8642, 92.5925),
        ];
        for &(gross, bps, expected_bps, expected_fee, expected_net) in vectors {
            let s = split(gross, bps);
            assert_eq!(s.fee_bps, expected_bps, "bps mismatch for gross={gross}, bps={bps}");
            assert_eq!(s.fee_points, expected_fee, "fee mismatch for gross={gross}, bps={bps}");
            assert_eq!(s.net_contributor_credit, expected_net, "net mismatch for gross={gross}, bps={bps}");
            assert_eq!(s.fee_recipient_handle, "@faddat");
            assert_eq!(s.fee_recipient_account, "faddat");
        }
    }

    #[test]
    fn negative_nan_and_inf_zero_out_credits() {
        let bad_gross = [0.0, -0.0, -1e-9, -10.0, -1e12, f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
        let bps_cases = [0, 500, FEE_BPS, MAX_FEE_BPS, 2_501, 9_999, u64::MAX];
        for gross in bad_gross {
            for bps in bps_cases {
                let s = split(gross, bps);
                assert_eq!(s.gross_points, 0.0);
                assert_eq!(s.fee_points, 0.0);
                assert_eq!(s.net_contributor_credit, 0.0);
                assert_eq!(s.fee_bps, bps.min(MAX_FEE_BPS));
                assert_eq!(s.fee_recipient_handle, "@faddat");
                assert_eq!(s.fee_recipient_account, "faddat");
            }
        }
    }

    /// Deterministic SplitMix64 PRNG so randomized property tests are reproducible without extra crates.
    struct SplitMix64(u64);

    impl SplitMix64 {
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }

        fn next_unit_f64(&mut self) -> f64 {
            // 53 bits of uniform precision in [0, 1)
            ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
        }
    }

    #[test]
    fn deterministic_randomized_fee_properties_6000_cases() {
        assert_eq!(FEE_BPS, 1_000);
        assert_eq!(MAX_FEE_BPS, 2_500);
        assert_eq!(FEE_RECIPIENT_HANDLE, "@faddat");
        assert_eq!(FEE_RECIPIENT_ACCOUNT, "faddat");

        let mut rng = SplitMix64(0x1af7_0fee_2027_0102);

        for case in 0..6_000usize {
            // Mix micro, typical proof-point, 4-decimal-grid, and large positive gross values.
            let scale = match case % 4 {
                0 => 0.05,
                1 => 250.0,
                2 => 50_000.0,
                _ => 1_000_000.0,
            };
            let g1 = rng.next_unit_f64() * scale;
            let g2 = g1 + rng.next_unit_f64() * scale;
            let g2_grid = g1 + 1e-4 + rng.next_unit_f64() * scale;

            let b1 = rng.next_u64() % 4_000;
            let b2 = b1.saturating_add(rng.next_u64() % 4_000);

            // Conservation, bounds, clamping, and recipient identity.
            let s1 = split(g1, b1);
            assert_eq!(s1.fee_bps, b1.min(MAX_FEE_BPS));
            assert_eq!(s1.fee_recipient_handle, "@faddat");
            assert_eq!(s1.fee_recipient_account, "faddat");
            assert!(s1.fee_points >= 0.0 && s1.net_contributor_credit >= 0.0);
            assert!(
                ((s1.fee_points + s1.net_contributor_credit) - s1.gross_points).abs() <= 1e-4,
                "case {case}: conservation violated for g={g1}, bps={b1}: {s1:?}"
            );

            // Clamping for bps > 2500.
            let over_bps = MAX_FEE_BPS + 1 + (rng.next_u64() % 1_000_000);
            let s_over = split(g1, over_bps);
            let s_cap = split(g1, MAX_FEE_BPS);
            assert_eq!(s_over, s_cap, "case {case}: bps={over_bps} did not clamp to {MAX_FEE_BPS}");

            // Monotonicity in gross: fee is strictly non-decreasing; net is strictly non-decreasing
            // across any step >= 1e-4 (the round4 quantum) and never drops by more than 1e-4 overall.
            let s_g2 = split(g2, b1);
            assert!(
                s1.fee_points <= s_g2.fee_points,
                "case {case}: fee decreased as gross grew ({g1} -> {g2}, bps={b1})"
            );
            assert!(
                s_g2.net_contributor_credit + 1e-4 >= s1.net_contributor_credit,
                "case {case}: net dropped >1e-4 as gross grew ({g1} -> {g2}, bps={b1})"
            );
            let s_g2_grid = split(g2_grid, b1);
            assert!(
                s1.fee_points <= s_g2_grid.fee_points && s1.net_contributor_credit <= s_g2_grid.net_contributor_credit,
                "case {case}: gross monotonicity violated ({g1} -> {g2_grid}, bps={b1})"
            );

            // Monotonicity in bps: fee non-decreasing, net non-increasing.
            let s_b2 = split(g1, b2);
            assert!(
                s1.fee_points <= s_b2.fee_points,
                "case {case}: fee decreased as bps grew ({b1} -> {b2}, g={g1})"
            );
            assert!(
                s1.net_contributor_credit >= s_b2.net_contributor_credit,
                "case {case}: net increased as bps grew ({b1} -> {b2}, g={g1})"
            );

            // Negative gross always zeros out.
            let s_neg = split(-(g1 + 1e-9), b1);
            assert_eq!(s_neg.gross_points, 0.0);
            assert_eq!(s_neg.fee_points, 0.0);
            assert_eq!(s_neg.net_contributor_credit, 0.0);
            assert_eq!(s_neg.fee_bps, b1.min(MAX_FEE_BPS));
        }
    }
}
