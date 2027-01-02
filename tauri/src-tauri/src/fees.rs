//! Protocol fee split — 10% of every verified proof's liquid points goes to the coordinator
//! account (`faddat`); the contributor is credited the remaining 90%.
//!
//! The hub (`hub-rs/src/main.rs`, `/public/settle`) is the source of truth and applies the same
//! formula at settlement. This module mirrors it so the app can show the split *before*
//! submitting and so both sides are pinned by the same tests.

pub const FEE_BPS: u64 = 1_000; // 10.00%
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
    let fee = round4(gross * fee_bps.min(2_500) as f64 / 10_000.0);
    FeeSplit {
        gross_points: gross,
        fee_bps: fee_bps.min(2_500),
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
}
