//! Canonical protocol fee accounting shared across LeftAFewThingsOut services.
//!
//! 10% of every verified proof's liquid points (`DEFAULT_FEE_BPS = 1000`) is credited
//! to the coordinator account `faddat` (`@faddat`); the contributor keeps 90%.

use serde::{Deserialize, Serialize};

pub const DEFAULT_FEE_BPS: u64 = 1_000;
pub const MAX_FEE_BPS: u64 = 2_500;
pub const FEE_RECIPIENT_HANDLE: &str = "@faddat";
pub const FEE_RECIPIENT_ACCOUNT: &str = "faddat";

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct FeeSplit {
    pub gross_points: f64,
    pub fee_bps: u64,
    pub fee_points: f64,
    pub net_contributor_credit: f64,
    pub fee_recipient_handle: &'static str,
    pub fee_recipient_account: &'static str,
}

/// Round to 4 decimal places using IEEE-754 ties-to-even (matching Python `round(x, 4)`).
#[inline]
pub fn round4(v: f64) -> f64 {
    (v * 10_000.0).round_ties_even() / 10_000.0
}

/// Compute the canonical protocol fee split (`fee = gross * bps / 10_000`, `net = gross - fee`).
/// Non-finite or negative gross points clamp to zero so rejected settlements never mint credit.
pub fn split_fee(gross_points: f64, fee_bps: u64) -> FeeSplit {
    let gross = if gross_points.is_finite() && gross_points > 0.0 {
        gross_points
    } else {
        0.0
    };
    let clamped_bps = fee_bps.min(MAX_FEE_BPS);
    let fee = round4(gross * clamped_bps as f64 / 10_000.0);
    let net = round4(gross - fee);
    FeeSplit {
        gross_points: gross,
        fee_bps: clamped_bps,
        fee_points: fee,
        net_contributor_credit: net,
        fee_recipient_handle: FEE_RECIPIENT_HANDLE,
        fee_recipient_account: FEE_RECIPIENT_ACCOUNT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_ten_percent_split_matches_hub_and_tauri() {
        let s = split_fee(46.0, DEFAULT_FEE_BPS);
        assert_eq!(s.fee_bps, 1_000);
        assert_eq!(s.fee_points, 4.6);
        assert_eq!(s.net_contributor_credit, 41.4);
        assert_eq!(s.fee_recipient_handle, "@faddat");
        assert_eq!(s.fee_recipient_account, "faddat");
    }

    #[test]
    fn negative_nan_and_inf_clamp_to_zero() {
        for bad in [-10.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0] {
            let s = split_fee(bad, DEFAULT_FEE_BPS);
            assert_eq!(s.gross_points, 0.0);
            assert_eq!(s.fee_points, 0.0);
            assert_eq!(s.net_contributor_credit, 0.0);
        }
    }

    #[test]
    fn bps_clamps_to_max_and_preserves_sum() {
        let s = split_fee(123.4567, 9_999);
        assert_eq!(s.fee_bps, MAX_FEE_BPS);
        assert!(((s.fee_points + s.net_contributor_credit) - s.gross_points).abs() <= 1e-4);
    }

    #[test]
    fn waiver_zero_bps_gives_full_credit() {
        let s = split_fee(75.5, 0);
        assert_eq!(s.fee_points, 0.0);
        assert_eq!(s.net_contributor_credit, 75.5);
    }

    struct SplitMix64(u64);

    impl SplitMix64 {
        fn new(seed: u64) -> Self {
            Self(seed)
        }

        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        /// Uniform dyadic `f64` in `[0.0, 1.0)`.
        fn next_unit_f64(&mut self) -> f64 {
            ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
        }

        fn next_quantized_gross(&mut self) -> f64 {
            let bucket = self.next_u64() % 4;
            let units = match bucket {
                0 => self.next_u64() % 10_000,          // 0.0000 .. 0.9999
                1 => self.next_u64() % 1_000_000,       // 0.0000 .. 99.9999
                2 => self.next_u64() % 100_000_000,     // 0.0000 .. 9_999.9999
                _ => self.next_u64() % 100_000_000_000, // 0.0000 .. 9_999_999.9999
            };
            (units as f64) / 10_000.0
        }

        fn next_continuous_gross(&mut self) -> f64 {
            let scale = match self.next_u64() % 4 {
                0 => 1.0,
                1 => 100.0,
                2 => 10_000.0,
                _ => 1_000_000.0,
            };
            self.next_unit_f64() * scale
        }

        fn next_bps(&mut self) -> u64 {
            match self.next_u64() % 5 {
                0 => 0,
                1 => DEFAULT_FEE_BPS,
                2 => MAX_FEE_BPS,
                3 => self.next_u64() % (MAX_FEE_BPS + 1),
                _ => MAX_FEE_BPS + 1 + (self.next_u64() % 100_000),
            }
        }
    }

    #[test]
    fn prop_fee_split_bounds_and_conservation_10k() {
        let mut rng = SplitMix64::new(0xFA00_DA7A_0000_0091);

        // 12,000 quantized 4-decimal ledger point pairs: strict bounds hold with zero slack.
        for i in 0..12_000 {
            let gross = rng.next_quantized_gross();
            let bps = rng.next_bps();
            let s = split_fee(gross, bps);

            assert_eq!(s.gross_points, gross, "iter {i}");
            assert_eq!(s.fee_bps, bps.min(MAX_FEE_BPS), "iter {i}");
            assert!(
                0.0 <= s.fee_points && s.fee_points <= s.gross_points,
                "fee out of [0, gross] at iter {i}: gross={gross}, bps={bps}, split={s:?}"
            );
            assert!(
                0.0 <= s.net_contributor_credit && s.net_contributor_credit <= s.gross_points,
                "net out of [0, gross] at iter {i}: gross={gross}, bps={bps}, split={s:?}"
            );
            assert!(
                ((s.fee_points + s.net_contributor_credit) - s.gross_points).abs() <= 1e-4,
                "conservation violated at iter {i}: gross={gross}, bps={bps}, split={s:?}"
            );
            assert_eq!(s.fee_recipient_handle, FEE_RECIPIENT_HANDLE);
            assert_eq!(s.fee_recipient_account, FEE_RECIPIENT_ACCOUNT);
        }

        // 10,000 continuous unrounded pairs: fee+net stays within 1e-4 of gross and non-negative.
        for i in 0..10_000 {
            let gross = rng.next_continuous_gross();
            let bps = rng.next_bps();
            let s = split_fee(gross, bps);

            assert!(s.fee_points >= 0.0, "negative fee at iter {i}");
            assert!(s.net_contributor_credit >= 0.0, "negative net at iter {i}");
            assert!(
                s.fee_points <= s.gross_points + 1e-4,
                "fee exceeded gross+1e-4 at iter {i}: gross={gross}, bps={bps}, split={s:?}"
            );
            assert!(
                s.net_contributor_credit <= s.gross_points + 1e-4,
                "net exceeded gross+1e-4 at iter {i}: gross={gross}, bps={bps}, split={s:?}"
            );
            assert!(
                ((s.fee_points + s.net_contributor_credit) - s.gross_points).abs() <= 1e-4,
                "continuous conservation violated at iter {i}: gross={gross}, bps={bps}, split={s:?}"
            );
        }
    }

    #[test]
    fn prop_fee_split_monotonicity_10k() {
        let mut rng = SplitMix64::new(0x1029_3847_56AF_BE01);

        // Monotonicity in gross (quantized 4-decimal: exact; continuous: net within 1e-4 rounding).
        for i in 0..12_000 {
            let bps = rng.next_bps();

            let q1 = rng.next_quantized_gross();
            let q2 = rng.next_quantized_gross();
            let (qg1, qg2) = if q1 <= q2 { (q1, q2) } else { (q2, q1) };
            let qs1 = split_fee(qg1, bps);
            let qs2 = split_fee(qg2, bps);
            assert!(
                qs1.fee_points <= qs2.fee_points,
                "quantized fee not monotone at iter {i}: ({qg1}, {qg2}, {bps}) -> ({qs1:?}, {qs2:?})"
            );
            assert!(
                qs1.net_contributor_credit <= qs2.net_contributor_credit,
                "quantized net not monotone at iter {i}: ({qg1}, {qg2}, {bps}) -> ({qs1:?}, {qs2:?})"
            );

            let c1 = rng.next_continuous_gross();
            let c2 = rng.next_continuous_gross();
            let (cg1, cg2) = if c1 <= c2 { (c1, c2) } else { (c2, c1) };
            let cs1 = split_fee(cg1, bps);
            let cs2 = split_fee(cg2, bps);
            assert!(
                cs1.fee_points <= cs2.fee_points,
                "continuous fee not monotone at iter {i}: ({cg1}, {cg2}, {bps}) -> ({cs1:?}, {cs2:?})"
            );
            assert!(
                cs1.net_contributor_credit <= cs2.net_contributor_credit + 1e-4 + 1e-9,
                "continuous net dropped more than rounding at iter {i}: ({cg1}, {cg2}, {bps}) -> ({cs1:?}, {cs2:?})"
            );
        }

        // Monotonicity in bps for 0 <= bps1 <= bps2 <= MAX_FEE_BPS.
        for i in 0..12_000 {
            let gross = if i % 2 == 0 {
                rng.next_quantized_gross()
            } else {
                rng.next_continuous_gross()
            };
            let b1 = rng.next_u64() % (MAX_FEE_BPS + 1);
            let b2 = rng.next_u64() % (MAX_FEE_BPS + 1);
            let (bps1, bps2) = if b1 <= b2 { (b1, b2) } else { (b2, b1) };
            let s1 = split_fee(gross, bps1);
            let s2 = split_fee(gross, bps2);
            assert!(
                s1.fee_points <= s2.fee_points,
                "fee not monotone in bps at iter {i}: gross={gross}, ({bps1}, {bps2}) -> ({s1:?}, {s2:?})"
            );
            assert!(
                s2.net_contributor_credit <= s1.net_contributor_credit,
                "net not antitone in bps at iter {i}: gross={gross}, ({bps1}, {bps2}) -> ({s1:?}, {s2:?})"
            );
        }
    }

    #[test]
    fn prop_bps_above_max_always_clamps_10k() {
        let mut rng = SplitMix64::new(0xC1A0_2500_DEAD_BEEF);
        let boundary_bps = [
            MAX_FEE_BPS + 1,
            2_501,
            5_000,
            10_000,
            99_999,
            u32::MAX as u64,
            u64::MAX,
        ];
        for &bps in &boundary_bps {
            let s = split_fee(123.4567, bps);
            assert_eq!(s.fee_bps, MAX_FEE_BPS);
            assert_eq!(s, split_fee(123.4567, MAX_FEE_BPS));
        }

        for i in 0..10_000 {
            let gross = rng.next_quantized_gross();
            let raw = rng.next_u64();
            let bps = if raw <= MAX_FEE_BPS {
                MAX_FEE_BPS + 1 + raw
            } else {
                raw
            };
            let s = split_fee(gross, bps);
            let at_max = split_fee(gross, MAX_FEE_BPS);
            assert_eq!(s.fee_bps, MAX_FEE_BPS, "iter {i}, bps={bps}");
            assert_eq!(
                s, at_max,
                "clamped split diverged at iter {i}: gross={gross}, bps={bps}"
            );
        }
    }

    #[test]
    fn prop_non_positive_and_non_finite_yield_zero() {
        let mut rng = SplitMix64::new(0x0000_BAD0_F00D_1234);
        let specials = [
            -0.0_f64,
            0.0_f64,
            -1e-12,
            -f64::MIN_POSITIVE,
            -f64::EPSILON,
            -1.0,
            -46.0,
            -f64::MAX,
            f64::NAN,
            -f64::NAN,
            f64::from_bits(0x7ff8_0000_0000_0001),
            f64::INFINITY,
            f64::NEG_INFINITY,
        ];
        let bps_cases = [
            0,
            1,
            DEFAULT_FEE_BPS,
            MAX_FEE_BPS,
            MAX_FEE_BPS + 1,
            u64::MAX,
        ];

        for &gross in &specials {
            for &bps in &bps_cases {
                let s = split_fee(gross, bps);
                assert_eq!(
                    (s.gross_points, s.fee_points, s.net_contributor_credit),
                    (0.0, 0.0, 0.0),
                    "special input {gross:?} with bps={bps}"
                );
                assert!(!s.gross_points.is_sign_negative());
                assert!(!s.fee_points.is_sign_negative());
                assert!(!s.net_contributor_credit.is_sign_negative());
            }
        }

        for i in 0..2_000 {
            let neg = -(rng.next_continuous_gross() + f64::MIN_POSITIVE);
            let bps = rng.next_bps();
            let s = split_fee(neg, bps);
            assert_eq!(
                (s.gross_points, s.fee_points, s.net_contributor_credit),
                (0.0, 0.0, 0.0),
                "negative input {neg} at iter {i}"
            );
            assert!(!s.gross_points.is_sign_negative());
            assert!(!s.fee_points.is_sign_negative());
            assert!(!s.net_contributor_credit.is_sign_negative());
        }
    }

    #[test]
    fn exact_ties_to_even_and_cross_service_vectors() {
        // Exact IEEE-754 half-way cases at the 4th decimal place (k / 32 * 10_000 = k * 625 / 2).
        // Ties-to-even distinguishes these from round-half-away-from-zero.
        assert_eq!(round4(0.03125), 0.0312); // 312.5 -> 312 (even)
        assert_eq!(round4(0.09375), 0.0938); // 937.5 -> 938 (even)
        assert_eq!(round4(0.15625), 0.1562); // 1562.5 -> 1562 (even)
        assert_eq!(round4(0.21875), 0.2188); // 2187.5 -> 2188 (even)
        assert_eq!(round4(-0.03125), -0.0312);
        assert_eq!(round4(-0.09375), -0.0938);

        // Exact split_fee ties-to-even vectors at 10% (DEFAULT_FEE_BPS = 1000).
        let ties_vectors: [(f64, u64, f64, f64); 4] = [
            (0.3125, DEFAULT_FEE_BPS, 0.0312, 0.2813),
            (0.9375, DEFAULT_FEE_BPS, 0.0938, 0.8437),
            (1.5625, DEFAULT_FEE_BPS, 0.1562, 1.4063),
            (2.1875, DEFAULT_FEE_BPS, 0.2188, 1.9687),
        ];
        for (gross, bps, expected_fee, expected_net) in ties_vectors {
            let s = split_fee(gross, bps);
            assert_eq!(s.fee_points, expected_fee, "gross={gross}, bps={bps}");
            assert_eq!(
                s.net_contributor_credit, expected_net,
                "gross={gross}, bps={bps}"
            );
        }

        // Canonical cross-service settlement vectors matching hub-rs and tauri/src-tauri/src/fees.rs.
        let cross_service_vectors: [(f64, u64, u64, f64, f64); 7] = [
            (46.0, 500, 500, 2.3, 43.7),
            (46.0, 1_000, 1_000, 4.6, 41.4),
            (100.0, 1_000, 1_000, 10.0, 90.0),
            (28.0, 1_000, 1_000, 2.8, 25.2),
            (123.4567, 1_000, 1_000, 12.3457, 111.111),
            (100.0, 99_999, MAX_FEE_BPS, 25.0, 75.0),
            (46.0, 0, 0, 0.0, 46.0),
        ];
        for (gross, raw_bps, expected_bps, expected_fee, expected_net) in cross_service_vectors {
            let s = split_fee(gross, raw_bps);
            assert_eq!(s.fee_bps, expected_bps, "gross={gross}, raw_bps={raw_bps}");
            assert_eq!(
                s.fee_points, expected_fee,
                "gross={gross}, raw_bps={raw_bps}"
            );
            assert_eq!(
                s.net_contributor_credit, expected_net,
                "gross={gross}, raw_bps={raw_bps}"
            );
        }
    }
}
