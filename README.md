# template-cloud-rust

Starter template for PhyStack **CLOUD** apps in Rust — a server-side service
that connects to PhyHub via [`phystack-hub-client`](https://crates.io/crates/phystack-hub-client),
receives operator-configured settings through Cloud twin desired properties,
and emits analytics events back via `SignalsService`. Scaffolded by the
PhyStack CLI (`phy app init --type cloud --lang rust`) or usable directly.

## Connection model

`PhyHubClient::connect(PhyHubClientParams::CloudApp(...))` exchanges your
`PHYSTACK_APP_REGISTRATION_ID` and `PHYSTACK_APP_SECRET` for a short-lived JWT,
opens a Socket.IO v4 session to PhyHub, and refreshes the JWT automatically.
Active installations arrive via `client.get_cloud_twins()`, with live changes
streamed over `client.on_cloud_twin_created()`, `client.on_cloud_twin_updated()`,
and `client.on_cloud_twin_deleted()`.

## Setup

```bash
phy app create my-cloud-app --type cloud   # register (once) — prints one-time credentials
cp .env.example .env
# fill in PHYSTACK_APP_REGISTRATION_ID, PHYSTACK_APP_SECRET, PHYSTACK_CORE_API_URL, PHYSTACK_PHYHUB_URL
cargo build
cargo run
```

## Build & publish

```bash
bun run pub   # stage schemas + cargo build --release + submit + publish
```

`pub` runs `bun run build && phy app build create $npm_package_name --dir . --publish`;
`bun run schema` stages `schema.json`, `meta-schema.json`, `analytics-schema.json`,
and `manifest.json` into `build/`. Publishing ships the schemas so the Console
can render settings — the process itself is hosted by you.

## What's in here

| File | Purpose |
|------|---------|
| `src/main.rs` | Entrypoint — `phystack-hub-client` Cloud App connection, twin lifecycle, `SignalsService` |
| `Cargo.toml` | Rust deps (`phystack-hub-client`, `tokio`, `serde`, `tracing`, `anyhow`) |
| `schema.json` | Operator-editable settings schema |
| `meta-schema.json` | Console UI hints |
| `analytics-schema.json` | Event types this app emits |
| `manifest.json` | App kind and runtime metadata |
| `package.json` | PhyStack registration metadata (no Node deps) |

## Resilience contract

Persist each twin's settings to your own store on **every** twin update
(`on_cloud_twin_updated`) and operate from your own store at runtime. PhyHub
delivers lifecycle updates; it does not own your application state.
