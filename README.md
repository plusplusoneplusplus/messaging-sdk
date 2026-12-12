# whatsapp-sdk

Standalone Rust crates for WhatsApp messaging:

| Crate | Purpose |
|---|---|
| [`whatsapp`](crates/whatsapp) | WhatsApp connector over [whatsapp-rust](https://crates.io/crates/whatsapp-rust): QR pairing, reconnect, text and media send, lazy inbound image download |
| [`messaging-connector`](crates/messaging-connector) | Provider-neutral messaging contracts (`MessagingConnector`, inbound/outbound types). The `napi` feature derives N-API DTOs |

No Node runtime required. Not yet on crates.io. Depend on them by git tag:

```toml
whatsapp = { git = "https://github.com/plusplusoneplusplus/whatsapp-sdk", tag = "v0.1.0" }
```

`scripts/ci.sh` runs everything CI runs.

## License

MIT
