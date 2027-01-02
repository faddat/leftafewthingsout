#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

fn main() {
    lts_receipts::entry("flush_submit_queue");
}
