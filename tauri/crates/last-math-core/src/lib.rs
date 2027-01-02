//! Shared runtime for the terminal and WebView frontends.
//! Keep existing source paths stable for the concurrent platform build.
//! These modules are compiled only here, never in a frontend.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
#[path = "../../../src-tauri/src/accounts.rs"]
pub mod accounts;
#[path = "../../../src-tauri/src/catalog.rs"]
pub mod catalog;
#[path = "../../../src-tauri/src/fees.rs"]
pub mod fees;
#[path = "../../../src-tauri/src/gpu.rs"]
pub mod gpu;
#[path = "../../../src-tauri/src/hunter.rs"]
pub mod hunter;
#[path = "../../../src-tauri/src/llm.rs"]
pub mod llm;
#[path = "../../../src-tauri/src/mesh.rs"]
pub mod mesh;
#[path = "../../../src-tauri/src/pkce.rs"]
pub mod pkce;
#[path = "../../../src-tauri/src/prover.rs"]
pub mod prover;
#[path = "../../../src-tauri/src/secrets.rs"]
pub mod secrets;
#[path = "../../../src-tauri/src/state.rs"]
pub mod state;
#[path = "../../../src-tauri/src/swarm.rs"]
pub mod swarm;
pub mod actions;
pub mod auth;
pub mod compute;
pub mod network;
