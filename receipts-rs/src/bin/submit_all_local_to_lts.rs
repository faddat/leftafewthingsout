#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

fn main() {
    lts_receipts::entry("submit_all_local_to_lts");
}
