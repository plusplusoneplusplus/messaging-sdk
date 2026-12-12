# messaging-sdk

Rust crates for messaging networks, one Cargo workspace. Teams and WhatsApp today; Slack and a shared client model (`messaging-core`) are planned.

| Crate | Purpose |
|---|---|
| [`teams`](crates/teams) | Account-pinned, bounded Microsoft Teams client over Graph, IC3, MCP and Trouter notifications, plus a read-only `teams` CLI. Auth from [auth-sdk](https://github.com/plusplusoneplusplus/auth-sdk). Contracts: [AGENTS.md](crates/teams/AGENTS.md) |
| [`whatsapp`](crates/whatsapp) | WhatsApp connector over [whatsapp-rust](https://crates.io/crates/whatsapp-rust): QR pairing, reconnect, text and media send, lazy inbound image download |
| [`messaging-connector`](crates/messaging-connector) | Provider-neutral messaging contracts (`MessagingConnector`, inbound/outbound types). The `napi` feature derives N-API DTOs |

No Node runtime required. Not yet on crates.io. Depend on a crate by git tag:

```toml
teams = { git = "https://github.com/plusplusoneplusplus/messaging-sdk", tag = "v0.1.0", default-features = false, features = ["graph"] }
whatsapp = { git = "https://github.com/plusplusoneplusplus/messaging-sdk", tag = "v0.1.0" }
```

This repo replaces [teams-sdk](https://github.com/plusplusoneplusplus/teams-sdk) and [whatsapp-sdk](https://github.com/plusplusoneplusplus/whatsapp-sdk); both histories are kept here. `scripts/ci.sh` runs everything CI runs.

## License

MIT
