# LeftAFewThingsOut developer task runner (https://github.com/casey/just)

default:
    @just --list

fmt:
    cargo fmt --all -- --check
    cargo fmt --manifest-path tauri/Cargo.toml --all -- --check
    cargo fmt --manifest-path public-iroh-rs/Cargo.toml -- --check

lint:
    cargo clippy --workspace --all-targets -- -D warnings

test:
    cargo test --workspace

tauri-test:
    cargo test --workspace --locked --manifest-path tauri/Cargo.toml

public-iroh-test:
    cargo test --locked --manifest-path public-iroh-rs/Cargo.toml

test-all: test tauri-test public-iroh-test

build-hub:
    cargo build --release -p iroh-cluster-hub

build-workers:
    cargo build --release -p lts-worker -p lts-gpu -p lts-fleet -p swarm-visualizer

bench-a085053 start="100000000001" count="500000" k="512":
    cargo run --release -p lts-worker -- bench {{start}} {{count}} {{k}}

gpu-self-test start="100000000001" count="4096":
    cargo run --release -p lts-gpu -- self-test {{start}} {{count}}

status:
    cargo run --release -p lts-fleet -- status

tauri-dev:
    cd tauri && cargo tauri dev

audit:
    cargo audit --file Cargo.lock
    cargo audit --file tauri/Cargo.lock
    cargo audit --file public-iroh-rs/Cargo.lock
