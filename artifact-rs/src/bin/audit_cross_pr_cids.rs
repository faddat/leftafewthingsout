#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

fn main() {
    lts_artifact::entry("audit_cross_pr_cids");
}
