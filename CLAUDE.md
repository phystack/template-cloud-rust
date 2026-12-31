# CLAUDE.md — template-cloud-rust

Starter template for PhyStack **CLOUD** apps in Rust: a single server-side
process serving all installations of the app across every tenant via
`phystack-hub-client` (`PhyHubClient::connect(PhyHubClientParams::CloudApp(...))`).
Scaffolded by `phy app init <name> --type cloud --lang rust`.

## Commands

| Command | What it runs |
|---|---|
| `cargo build` / `cargo run` | Build / run the app |
| `bun run schema` | Copy `schema.json`, `meta-schema.json`, `analytics-schema.json`, `manifest.json` into `build/` |
| `bun run build` | `bun run schema && cargo build --release` |
| `bun run pub` | `bun run build && phy app build create $npm_package_name --dir . --publish` |

The `bun run` scripts exist only for the publish pipeline (`package.json`
carries PhyStack registration metadata, no Node dependencies); day-to-day
development is plain `cargo`.

## Dev loop

- No device simulator — cloud apps connect straight to PhyHub. Credentials
  live in `.env` (copy from `.env.example`): `PHYSTACK_APP_REGISTRATION_ID`
  (fallback `APP_ID`), `PHYSTACK_APP_SECRET` (fallback `APP_SECRET`),
  `PHYSTACK_CORE_API_URL` (local dev: `http://localhost:14080`),
  `PHYSTACK_PHYHUB_URL` (fallback `PHYHUB_URL`, local dev:
  `http://localhost:14400`), `PHYSTACK_REGION`, `RUST_LOG`.
- Schemas are hand-written JSON at the repo root (no `ts-schema` pipeline):
  `schema.json` (operator settings), `meta-schema.json` (Console UI hints),
  `analytics-schema.json` (emitted events). Edit them directly.

## Connection model

`PhyHubClient::connect(PhyHubClientParams::CloudApp(...))` exchanges the
secret for a short-lived JWT (`POST /2026-03/cloud-apps/{id}/token`), opens
one Socket.IO v4 connection, and refreshes the JWT proactively. Twins hydrate
via `client.get_cloud_twins()` on connect, then stream via
`on_cloud_twin_created`, `on_cloud_twin_updated`, and `on_cloud_twin_deleted`.
Analytics events are validated, short-key encoded, and emitted through
`SignalsService`.

## Publish flow (new `phy` CLI grammar)

```bash
phy login
phy app create <name> --type cloud   # register (once), prints one-time credentials
bun run pub                          # stage schemas, submit + publish (no container image)
```

Publishing ships the schemas + manifest so the Console can render settings;
the process itself is hosted by you.

## Layout

| Path | Purpose |
|---|---|
| `src/main.rs` | Entrypoint — `phystack-hub-client` Cloud App connection, twin lifecycle, `SignalsService` |
| `schema.json` / `meta-schema.json` / `analytics-schema.json` | Hand-written schemas (root, staged into `build/`) |
| `manifest.json` | App kind + runtime metadata |
| `package.json` | PhyStack registration metadata only |
| `.env.example` | Required environment variables |

## Gotchas

- `application-type` in `package.json` must stay `cloud`; the `package.json`
  `name` is the app name used by `pub` (`$npm_package_name`).
- `phy app init` patches `name = "PLACEHOLDER"` in `Cargo.toml`, `"name"` in
  `package.json`, and `"name"` in `manifest.json`.
- Resilience contract: persist twin settings to your own store on every update
  and operate from that store — PhyHub delivers updates, it does not own state.
- `build/` and `target/` are generated outputs and git-ignored — never commit them.
- TypeScript sibling: [template-cloud-typescript](https://github.com/phystack/template-cloud-typescript)
  implements the exact same contract via `@phystack/hub-client`.
