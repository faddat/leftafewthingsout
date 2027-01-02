#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

fn main() {
    lts_receipts::entry("remote_check_and_submit");
}
