# messaging-sdk

Rust crates for messaging networks, one Cargo workspace. Teams, WhatsApp, Slack, Discord, Telegram (bots and personal accounts) and Matrix, all behind one client model (`messaging-core`).

| Crate | Purpose |
|---|---|
| [`messaging-core`](crates/messaging-core) | The shared client model: conversations, messages, participants, attachments, presence, one `Event` stream, opaque cursors, and the `MessagingClient` trait whose methods default to `Unsupported`. `capabilities()` says what each network implements |
| [`teams`](crates/teams) | Account-pinned, bounded Microsoft Teams client over Graph, IC3, MCP and Trouter notifications, plus a read-only `teams` CLI. Auth from [auth-sdk](https://github.com/plusplusoneplusplus/auth-sdk). Contracts: [AGENTS.md](crates/teams/AGENTS.md) |
| [`whatsapp`](crates/whatsapp) | WhatsApp connector over [whatsapp-rust](https://crates.io/crates/whatsapp-rust): QR pairing, reconnect, text and media send, lazy inbound image download |
| [`slack`](crates/slack) | Slack client for an internal app: Web API for reads and writes, Socket Mode for live events. The `mock` feature adds an in-memory Slack workspace (`slack::mock`) to test against |
| [`discord`](crates/discord) | Discord bot client: REST API v10 for reads and writes, the Gateway for live events, resumed after a drop. The `mock` feature adds an in-memory Discord (`discord::mock`) to test against |
| [`telegram`](crates/telegram) | Telegram bot client over the Bot API with long polling. No chat list or history: the Bot API has none. The `mock` feature adds an in-memory Bot API (`telegram::mock`) to test against |
| [`telegram-user`](crates/telegram-user) | Client for a personal Telegram account over MTProto, Telegram's own protocol: sign-in with phone, code and password, chat list, history and live events. Leaves out broadcast channels and end-to-end encrypted secret chats. The `mock` feature adds an in-memory Telegram (`telegram_user::mock`) to test against |
| [`matrix`](crates/matrix) | Matrix client for any homeserver over the client-server API. No end-to-end encryption, so it refuses to write into encrypted rooms. The `mock` feature adds an in-memory homeserver (`matrix::mock`) to test against |
| [`messaging-store`](crates/messaging-store) | Local message store: the `MessageStore` trait (atomic write batches, merge rules, sync bookkeeping, send queue, local search), the host's `StoreHost` (location, key, retention), an in-memory backend, a SQLite backend for every platform (full-text search, retention) and conformance tests every backend runs. Contracts: [AGENTS.md](crates/messaging-store/AGENTS.md) |
| [`messaging-session`](crates/messaging-session) | One signed-in account as a chat app shows it, for any `MessagingClient`: chats from the store, kept in step within the network's rate limit, channels from the network, live events and notifications. Used from Node (`MessagingSession`) and from Rust hosts |
| [`messaging-rules`](crates/messaging-rules) | The decisions behind sync and the send queue, proved for every input with [Verus](https://github.com/verus-lang/verus). [What is proved](crates/messaging-rules/README.md) |
| [`messaging-connector`](crates/messaging-connector) | Provider-neutral messaging contracts (`MessagingConnector`, inbound/outbound types). The `napi` feature derives N-API DTOs |
| [`messaging-http`](crates/messaging-http) | Bounded HTTP and WebSocket transport for adapters over a public web API: HTTPS only (plain on loopback for tests), no redirects or retries, errors with delivery evidence |
| [`messaging-testkit`](crates/messaging-testkit) | Tests only: mock server plumbing (loopback and in-process, request log, fault injection) and the conformance checks every `MessagingClient` must pass |

`slack::SlackClient`, `discord::DiscordClient`, `telegram::TelegramClient`, `telegram_user::TelegramUserClient` and `matrix::MatrixClient` implement `MessagingClient` directly. The other two have a `client` feature with their adapter: `teams::TeamsMessagingClient` (Graph, MCP or IC3 reads; on IC3 also chat writes, read position and live messages from Trouter, otherwise change hints) and `whatsapp::WhatsAppClient` (live messages, groups and members, send, media, reactions, edit, delete, read receipts, typing). A UI written against `MessagingClient` works with all of them. For tests, Teams and WhatsApp also have a `mock` feature: `teams::mock::MockTeamsServer` is an in-memory Teams chat service speaking the typed interface in `teams::wire`, including live events over Trouter, and `whatsapp::mock::MockWhatsAppServer` is an in-memory `WhatsAppBackend` (WhatsApp's own protocol is end-to-end encrypted, so its mock sits just above the network library). Both come with a controller that seeds chats, acts as other people and injects failures. `teams::live::LiveWatch` streams the Teams events and notifications a chat view shows. `messaging_core::notify::Notifier` turns any client's events into new-message notifications (direct messages, mentions, replies to you; mute, do-not-disturb, unread counts for a badge) with one policy for every network.

No Node runtime required. Not yet on crates.io. Depend on a crate by git tag:

```toml
teams = { git = "https://github.com/plusplusoneplusplus/messaging-sdk", tag = "v0.1.0", default-features = false, features = ["graph"] }
whatsapp = { git = "https://github.com/plusplusoneplusplus/messaging-sdk", tag = "v0.1.0" }
```

This repo replaces [teams-sdk](https://github.com/plusplusoneplusplus/teams-sdk) and [whatsapp-sdk](https://github.com/plusplusoneplusplus/whatsapp-sdk); both histories are kept here. `scripts/ci.sh` runs everything CI runs.

## Node bindings

`node/` holds the N-API bindings: the `messaging-node` crate (Teams IC3
session, WhatsApp messaging connector, local message store, messaging session)
and a TypeScript wrapper over it. `MessagingSession.connectSlack` runs a Slack
account on a store, `connectTelegram` a personal Telegram account that
`TelegramSignIn` signed in; `startMockSlackServer` and
`startMockTelegramServer` serve in-memory ones to test against. `MessageStore` opens a store in an app-owned directory;
`TeamsIc3Session.attachStore` keeps it in step (`syncOnce`, `backfill`, live
`watch` events, and the offline send queue: `queueSend`, `flushOutbox`,
`retrySend`, `discardSend`).

```sh
cd node
npm ci
npm run build:native   # builds messaging-node.<triple>.node and src/native-bindings.ts
npm test
```

An app that links several SDKs' bindings into one addon depends on the
`messaging-node` crate as an rlib, calls `messaging_node::link()` so the
linker keeps it, and passes its loaded module to `configureNativeAddon()`.

## License

MIT
