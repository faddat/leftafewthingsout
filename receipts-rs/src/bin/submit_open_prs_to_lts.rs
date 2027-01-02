#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

fn main() {
    lts_receipts::entry("submit_open_prs_to_lts");
}
