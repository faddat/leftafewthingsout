#![deny(clippy::unwrap_used, clippy::expect_used)]

pub mod fees;
pub mod math;
pub mod security;
pub mod storage;

pub const API_VERSION: &str = "v1";
pub const PROTOCOL_EPOCH: &str = "genesis-v1";
pub const ALPN_PUBLIC: &[u8] = b"lafto/public/v1";
pub const ALPN_CONTROL: &[u8] = b"lafto/control/v1";
