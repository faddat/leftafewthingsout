#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

fn main() {
    lts_receipts::entry("check_and_submit");
}
