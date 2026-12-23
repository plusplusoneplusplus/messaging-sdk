# teams

Rust crate (`teams`) in [messaging-sdk](../../README.md). No npm package, N-API, Node, application policy, or persistence. Depends on [auth-sdk](https://github.com/plusplusoneplusplus/auth-sdk) by git tag. Default features `graph` and `cli`. Library-only consumers disable defaults and optionally enable `graph`. MCP, IC3, and Trouter always compile.

Callers own credential-source policy. `azure_cli` adapts auth to the Teams token provider. A client is immutable config. A session owns account, generation, cancellation, and MCP state. `reconnect` revokes the session and its clones.

## Rules

- No backend fallback, URL override, write replay, or cross-region retry. A read's HTTP 401 refreshes once for the same account; HTTP 403 never refreshes. Transport errors are not retried and redirects are rejected.
- Message bodies and tokens have no `Debug` or `Serialize` and are never logged or cached. Credential metadata comes from the trusted provider, never from parsing a JWT; usernames are not Teams identity.
- Graph reads use stable v1.0. Skip only known system events.
- MCP tools must be advertised by the server. Initialization publishes session state only when it is complete.
- IC3 writes take an explicit target. Rust owns payloads, routes, cancellation and delivery errors; callers own recipient checks and retries. Being able to read a roster is not permission to write.
- Notifications (Trouter) are hints, not message authority: startup, reconnect, loss and overflow need the caller to reconcile.
- Cursors are opaque and scoped to one session, backend and collection.
- Sign-in never starts by itself. A missing credential is an authentication error before any network call.

## Capability

| Capability | Graph | MCP | IC3 |
|---|---|---|---|
| Chat discovery | Paged | Bounded `ListChats` | Paged supported types |
| Teams/channels | Supported | Advertised tools | Unsupported |
| Chat history/detail | Supported | Supported | Exact type check; `48:notes` self stream |
| Channel history | Separate collections | Separate collections | Unsupported |
| Participants | Member pages | Advertised tools | Chat roster only |
| Self send | Unsupported | Unsupported | `48:notes` |
| Ordinary chat send | Existing chat, no mentions | Unsupported | Explicit primitive with mentions, quote and inline images; caller authorizes |
| Channel send/reply | Supported | Unsupported | Explicit conversation/thread primitive; caller authorizes |
| Reactions | Channel Like | Unsupported | Exact-id emotions route and caller-selected key |
| Notifications | Unsupported | Unsupported | Trouter hints |

The `client` feature adds `TeamsMessagingClient`, the messaging-core adapter. A client built with `Backend::Ic3` acts as the user's own client: it writes to chats directly and gets live messages; other backends get change hints only. Files and inline images arrive as metadata with a link, and provider names and links are untrusted. An IC3 client can download inline images by attachment id (`ams/<host>/<object>`, media hosts on an allowlist) and, in chats, link mentions, quote the message it replies to, and send images (PNG, JPEG, GIF, WebP; up to 10 of 10 MB, uploaded to the Teams media service). Other files are `Unsupported`. Media headers and the APAC media hosts are not yet checked against a live tenant.

## Wire definition and mock

`wire` is the typed definition of the IC3 chatsvc and AMS endpoints the SDK calls: request and response bodies plus `Route`, which names the endpoint of a method and URL. IC3 and AMS write bodies are built from these types. `wire::Message` has no `Debug` output for its text. `wire::trouter` defines the live-event side: the Trouter frames, the event bodies (`NewMessage`, `EditedMessage`, `ConversationUpdate` for the account's read position) and the registrar body the client sends.

The `mock` feature adds `mock::MockTeamsServer`, an in-memory Teams chat service that answers every `Route` with real state and the service's statuses (401 when signed out, 403 on someone else's message, 404 for chats the account is not in, 400 for bad bodies). It is an `HttpTransport`, so it runs in process with no URL override. `controller()` seeds people and chats, posts and reacts as other people, fails the next request, and reads back what was sent. It is also a `NotificationConnector` (`TeamsClientBuilder::notification_connector`): it speaks the Trouter handshake and registrar, then pushes every change to a chat the account is in (new, edited and deleted messages, others typing, the account's read position) to each registered connection. The controller can drop connections, refuse reconnects and report lost events; a dropped connection misses changes until it registers again, so clients must resync. Its clock is real time, as message ids are arrival times. `tests/mock_server.rs` and `tests/mock_live.rs` drive `TeamsMessagingClient` through it.

`oauth` signs a desktop user in through auth-sdk, by default with Microsoft's public Azure CLI client ID. One stored credential serves both Graph and IC3.

## CLI

The `teams` executable is read-only: `list`, `view <chat-id>`, `watch --seconds <n>`. It defaults to IC3 in region `amer`. Auth is one source: an explicit token from `TEAMS_GRAPH_TOKEN` or `TEAMS_IC3_TOKEN` (with tenant, user and expiry), or Azure CLI; invalid values do not fall back. Output can contain message text, so keep it out of shared logs.

`scripts/ci.sh` tests this crate with each feature set. Install: `cargo install --locked --git https://github.com/plusplusoneplusplus/messaging-sdk teams`.
