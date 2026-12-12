# teams-sdk

Standalone Rust crate (`teams`): an account-pinned, bounded Microsoft Teams client over Graph, IC3, MCP and Trouter notifications, plus a read-only `teams` CLI. Authentication comes from [auth-sdk](https://github.com/plusplusoneplusplus/auth-sdk).

Not yet on crates.io. Depend on it by git tag:

```toml
teams = { git = "https://github.com/plusplusoneplusplus/teams-sdk", tag = "v0.1.0", default-features = false, features = ["graph"] }
```

Contracts, capabilities and CLI usage: [AGENTS.md](AGENTS.md). `scripts/ci.sh` runs everything CI runs.

## License

MIT
