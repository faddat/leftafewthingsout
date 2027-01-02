#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

fn main() {
    lts_artifact::entry("repo_wide_exact_cid_audit");
}
