# syntax=docker/dockerfile:1

FROM rust:1-bookworm AS builder

WORKDIR /src

# Copy only the Cargo workspace manifest, lockfile, and Rust workspace crates
# (never copy .git, runs/, queues/, join.txt, or any local secret files).
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY hub-rs ./hub-rs
COPY worker-rs ./worker-rs
COPY visualizer ./visualizer
COPY gpu-rs ./gpu-rs
COPY sweep-rs ./sweep-rs
COPY fleet-rs ./fleet-rs
COPY intake-rs ./intake-rs
COPY prover-rs ./prover-rs
COPY receipts-rs ./receipts-rs
COPY artifact-rs ./artifact-rs
COPY control-rs ./control-rs
COPY control-client-rs ./control-client-rs

RUN cargo build --release --locked \
    -p iroh-cluster-hub \
    -p lts-worker \
    -p swarm-visualizer

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl socat \
    && rm -rf /var/lib/apt/lists/*

RUN groupadd --gid 10001 lafto \
    && useradd --uid 10001 --gid 10001 --home-dir /var/lib/lafto --shell /usr/sbin/nologin lafto \
    && install -d -m 0700 -o lafto -g lafto \
        /var/lib/lafto \
        /var/lib/lafto/hub \
        /var/lib/lafto/worker \
        /var/lib/lafto/visualizer \
        /var/lib/lafto/config

COPY --from=builder /src/target/release/iroh-cluster-hub /usr/local/bin/iroh-cluster-hub
COPY --from=builder /src/target/release/lts-worker /usr/local/bin/lts-worker
COPY --from=builder /src/target/release/swarm-visualizer /usr/local/bin/swarm-visualizer

USER lafto
WORKDIR /var/lib/lafto

ENV HOME=/var/lib/lafto \
    IROH_HUB_DATA_DIR=/var/lib/lafto/hub \
    IROH_COORDINATOR_SECRET_FILE=/var/lib/lafto/config/coordinator_secret.txt \
    SWARM_VIS_DIR=/var/lib/lafto/visualizer \
    LTS_HUB_PORT=7420

EXPOSE 7420 7431

# Defaults to DEFAULT_FEE_BPS=1000 (10% protocol fee credited to @faddat).
CMD ["/usr/local/bin/iroh-cluster-hub", "--bind", "0.0.0.0", "--port", "7420"]
