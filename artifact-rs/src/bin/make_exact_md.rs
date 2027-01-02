#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

fn main() {
    lts_artifact::entry("make_exact_md");
}
