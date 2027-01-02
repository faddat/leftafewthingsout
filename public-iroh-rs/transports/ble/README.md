# lafto-ble

Independent experimental BLE-only adapter for Iroh 1.7.0. Its public API is
`bind(key, alpns).await -> Result<iroh::Endpoint, Box<dyn std::error::Error>>`.
It uses the existing Iroh identity and TLS implementation. Binding enables BLE
scanning/advertising; callers should expose that as an explicit user action.

The endpoint starts with the Minimal preset, removes IP and relay transports,
removes other address lookups, disables port mapping and optional network probes,
and installs only the BLE
transport, BLE discovery and its required connection deduplication hook. There
is no TCP/IP fallback. The underlying dependency enables some Iroh default
features at compile time; runtime configuration still disables their transports.

## Prerequisites

- Rust 1.95 or newer; Iroh 1.7.0 with `tls-ring-ml-kem` and
  `unstable-custom-transports`. The BLE crate is pinned to 0.6.0 because the
  custom-transport API is explicitly unstable.
- macOS/iOS: Bluetooth-capable hardware, Bluetooth permission and the app's
  Bluetooth usage description/entitlements appropriate to its packaging. Test
  the actual signed application; a successful library build does not establish
  permission or hardware operation.
- Linux: a working BLE adapter and BlueZ/D-Bus setup with permission for both
  scanning and peripheral advertising. Development headers/pkg-config may be
  required by the backend.
- Android: API 33 or newer, runtime scan/connect/advertise permissions and the
  blew Android/Tauri plugin initialization. Consult upstream platform setup
  before calling this library; it does not bootstrap Java/JNI or permission UI.
- Windows is not an upstream-supported platform for this transport.
- Two physical devices are required. Two processes, or two adapters on one
  machine, do not validate discovery: upstream uses the default controller.
  Both peers need this transport and matching application ALPNs.

The BLE implementation begins with GATT and can upgrade to L2CAP. It falls back
to GATT if L2CAP fails; this is still BLE, not an IP fallback. No radio tests run
as part of the library build. A public IP-only gateway cannot become reachable
over BLE merely by putting its ticket into this client.

## Licensing and validation

`iroh-ble-transport` 0.6.0 is AGPL-3.0-or-later, with a commercial option offered
upstream. Resolve its distribution implications before shipping it with a
differently licensed application. This adapter makes no production-readiness
claim; upstream labels the transport experimental.

Build only (does not activate Bluetooth):

```sh
cargo check --manifest-path Cargo.toml -j 2
```

The separate gateway binary is opt-in: build with `cargo build --features
gateway -j 2`. It delegates HTTP policy and CLI handling to `public-iroh` and
passes `true` for BLE-only operation. The base adapter has no gateway dependency
enabled. Merely compiling either target does not activate Bluetooth.

Validated locally on macOS with Rust 1.98.1: `cargo check --lib` and
`cargo check --features gateway` passed with Iroh/noq-udp 1.7.0 and BLE transport
0.6.0. Dependencies were fetched into a temporary Cargo home, at most two build
jobs. The final check was offline. No Bluetooth permission request, adapter scan,
gateway launch, linked executable build or hardware test was performed.

References:
- https://github.com/mcginty/iroh-ble-transport
- https://docs.rs/crate/iroh-ble-transport/0.6.0
- https://docs.rs/iroh/1.7.0/iroh/endpoint/struct.Builder.html
