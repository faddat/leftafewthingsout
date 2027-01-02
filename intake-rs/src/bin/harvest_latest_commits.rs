#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

fn main() {
    lts_intake::entry(lts_intake::harvest_latest);
}
