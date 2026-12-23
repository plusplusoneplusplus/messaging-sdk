/* eslint-disable */
/**
 * The `messaging-node` crate's type surface, generated from its `#[napi]` items
 * by `npm run build:native`. Do not edit.
 *
 * Declarations only: the implementations come from the binary the loader
 * resolves.
 */

export declare const enum MessagingConnectorStatus {
  Disconnected = 'disconnected',
  Connecting = 'connecting',
  Authenticating = 'authenticating',
  Pairing = 'pairing',
  Connected = 'connected',
  Busy = 'busy',
  Error = 'error',
}

export declare const enum MessagingDelivery {
  NotAttempted = 'NotAttempted',
  Rejected = 'Rejected',
  Unknown = 'Unknown',
}

export declare const enum MessagingErrorCode {
  Disconnected = 'Disconnected',
  Configuration = 'Configuration',
  Authentication = 'Authentication',
  Permission = 'Permission',
  NotFound = 'NotFound',
  RateLimited = 'RateLimited',
  Rejected = 'Rejected',
  Protocol = 'Protocol',
  Network = 'Network',
  Invalid = 'Invalid',
  SizeLimit = 'SizeLimit',
  Unsupported = 'Unsupported',
  Storage = 'Storage',
  Connection = 'Connection',
  Timeout = 'Timeout',
  Cancelled = 'Cancelled',
  Closed = 'Closed',
  Send = 'Send',
  Read = 'Read',
  Download = 'Download',
}

/** Safe failure evidence; never contains provider responses, URLs, or credentials. */
export interface MessagingFailure {
  code: MessagingErrorCode
  delivery: MessagingDelivery
  retryable: boolean
  retryAfterMs?: number
}

export interface MessagingMention {
  id: string
  displayName: string
}

export interface MessagingPairingChallenge {
  kind: string
  code: string
}

export interface MessagingSendOptions {
  replyToId?: string
  mentions?: Array<MessagingMention>
}

export interface MessagingTarget {
  id: string
  name: string
}

/** Allowlisted WhatsApp routing evidence, never an SDK message or media key. */
export interface MessagingWhatsAppMetadata {
  chatJid: string
  participantJid?: string
  fromMe: boolean
  senderJid: string
}

/**
 * A SQLite message store in one directory. Clones of the native handle
 * share one connection; the file closes once `close` has run and every
 * clone (in-flight reads, an attached session's engine) is gone.
 */
export declare class NativeMessageStore {
  constructor(options: MessageStoreOptions)
  /** Most recent activity first. */
  conversations(account: StoreAccount, max: number): Promise<Array<StoredConversation>>
  messages(account: StoreAccount, conversationId: string, query: StoredMessagesQuery): Promise<Array<StoredMessage>>
  /** Case-insensitive full-text search, newest first. */
  search(account: StoreAccount, text: string, conversationId: string | undefined | null, max: number): Promise<Array<StoredSearchHit>>
  outbox(account: StoreAccount): Promise<Array<StoredOutboxItem>>
  /** Remove everything stored for the account (sign-out). */
  wipe(account: StoreAccount): Promise<undefined>
  /** Apply the retention limits now. Returns how many messages were removed. */
  enforceRetention(): number
  sizeBytes(): number
  /** Release this handle. Later calls fail with `Closed`. Idempotent. */
  close(): void
}

/** A provider-neutral session. The constructor currently selects WhatsApp. */
export declare class NativeMessagingConnector {
  constructor(options: NativeWhatsAppConnectorOptions, callback: (arg: NativeMessagingEvent) => Promise<undefined>)
  get provider(): string
  get generation(): number
  getStatus(): MessagingConnectorStatus
  isConnected(): boolean
  getLastError(): string | null
  /** Opaque paired-account identity, revoked synchronously on stop/disposal. */
  getMirrorAccountKey(): string | null
  start(requestId: number): Promise<undefined>
  stop(): Promise<undefined>
  send(requestId: number, target: string, text: string, options?: MessagingSendOptions | undefined | null): Promise<string>
  listTargets(requestId: number): Promise<Array<MessagingTarget>>
  resolveTarget(requestId: number, specJson: string): Promise<string>
  sendMedia(requestId: number, target: string, media: MessagingOutboundMedia, options?: MessagingSendOptions | undefined | null): Promise<string>
  react(requestId: number, target: string, messageId: string, reaction: string): Promise<undefined>
  cancel(requestId: number): void
  dispose(): void
}

export declare class NativeMessagingImage {
  get mimeType(): string
  download(requestId: number, maxBytes: number, timeoutMs?: number | undefined | null): Promise<Buffer>
  cancel(requestId: number): void
}

/** One signed-in account. The store it was made with may hold others too. */
export declare class NativeMessagingSession {
  /** Checks the tokens with Slack and starts the session. */
  static connectSlack(store: NativeMessageStore, options: SlackSessionOptions, onEvent: (event: MessagingSessionEvent) => void): Promise<NativeMessagingSession>
  /** Checks the sign-in with Telegram and starts the session. */
  static connectTelegram(store: NativeMessageStore, options: TelegramSessionOptions, onEvent: (event: MessagingSessionEvent) => void): Promise<NativeMessagingSession>
  account(): SessionAccount
  state(): SessionState
  totalUnread(): number
  /** `direct`, `group`, `channel`..., once the session has met it. */
  kind(conversationId: string): string | null
  /** Direct and group chats, newest activity first. */
  chats(): Promise<Array<StoredConversation>>
  /** The channels the account is in, by name. */
  channels(): Promise<Array<StoredConversation>>
  messages(conversationId: string, page?: string | undefined | null): Promise<SessionMessagePage>
  /** A message and the replies to it, oldest first. */
  thread(conversationId: string, rootMessageId: string): Promise<Array<StoredMessage>>
  /** Returns the new message's id. */
  send(conversationId: string, draft: SessionDraft): Promise<string>
  edit(conversationId: string, messageId: string, draft: SessionDraft): Promise<undefined>
  delete(conversationId: string, messageId: string): Promise<undefined>
  /** `reaction` is an emoji or the network's name for one. */
  react(conversationId: string, messageId: string, reaction: string): Promise<undefined>
  setTyping(conversationId: string): Promise<undefined>
  /** Moves the read position on the network and clears notifications. */
  markRead(conversationId: string, messageId: string): Promise<undefined>
  /** Clears notifications without telling the network. */
  viewed(conversationId: string): void
  setMuted(conversationId: string, muted: boolean): void
  setNotifyPolicy(policy: SessionNotifyPolicy): void
  download(conversationId: string, messageId: string, attachmentId: string, maxBytes: number): Promise<Buffer>
  /** Searches the stored chats, newest first. */
  search(text: string, conversationId: string | undefined | null, max: number): Promise<Array<StoredSearchHit>>
  /** Ends the sign-in on the network, where it has one to end. */
  signOut(): Promise<undefined>
  /**
   * Ends the live connection and lets go of the store; no events follow and
   * later calls fail with `Closed`. Idempotent.
   */
  close(): void
}

/**
 * A workspace with only the signed-in account, `U0ME`, in it. The methods
 * ending in `As` act as another person.
 */
export declare class NativeMockSlackServer {
  static start(): Promise<NativeMockSlackServer>
  get baseUrl(): string
  get token(): string
  get appToken(): string
  get userId(): string
  addUser(userId: string, name: string): void
  /** Adds a channel with the account and `others` in it. */
  addChannel(channelId: string, name: string, others: Array<string>): void
  addDirectMessage(channelId: string, other: string): void
  addGroupMessage(channelId: string, others: Array<string>): void
  /**
   * `text` is in Slack's markup, so `<@U0ME>` mentions the account.
   * Returns the message's ts.
   */
  postAs(userId: string, channelId: string, text: string, threadTs?: string | undefined | null): string
  shareFileAs(userId: string, channelId: string, name: string, mimeType: string, data: Buffer): string
  edit(channelId: string, ts: string, text: string): void
  delete(channelId: string, ts: string): void
  /** Oldest first, thread replies included. */
  messages(channelId: string): Array<MockSlackMessage>
  readUpTo(channelId: string): string | null
  /** Refuses the token from now on. */
  revoke(): void
  /** Answers the next call of a Web API method with a Slack error code. */
  refuseNext(method: string, code: string): void
  /** Cuts the live connection. */
  dropConnection(): void
  /** Waits until `count` live connections were made in total. */
  connected(count: number): Promise<undefined>
  /** Stops the server. Idempotent. */
  close(): void
}

/** An in-memory Teams chat service whose account is `userId`. */
export declare class NativeMockTeamsServer {
  constructor(userId: string, displayName: string)
  addUser(userId: string, displayName: string): void
  /** `kind` is `oneOnOne`, `group` or `meeting`. Returns the chat id. */
  createChat(kind: string, topic: string | undefined | null, members: Array<string>): string
  /** Post `html` as `userId`. Returns the message id. */
  postAs(userId: string, chatId: string, html: string): string
  /** Edit `userId`'s own message as if they changed it in Teams. */
  editAs(userId: string, chatId: string, messageId: string, html: string): void
  /** Delete `userId`'s own message as if they deleted it in Teams. */
  deleteAs(userId: string, chatId: string, messageId: string): void
  /** Show `userId` typing in a chat. */
  typingAs(userId: string, chatId: string): void
  /** The account read the chat up to `messageId` on another device. */
  readElsewhere(chatId: string, messageId: string): void
  /**
   * Drop every live connection; changes until the session registers
   * again are not sent.
   */
  dropConnections(): void
  /** Refuse the next `count` live connection attempts. */
  refuseConnections(count: number): void
  /** Tell live connections that events were lost on the service side. */
  loseEvents(): void
  /** Live connections registered for events. */
  connections(): number
  reactAs(userId: string, chatId: string, messageId: string, key: string): void
  /** Answer the next request with `status` instead of doing it. */
  failNext(status: number, retryAfterSeconds?: number | undefined | null): void
  /** Every request fails with 401 from now on. */
  signOut(): void
  /** The chat's messages, oldest first. */
  messages(chatId: string): Array<MockTeamsMessage>
  readPosition(chatId: string): string | null
  typingCount(chatId: string): number
  /** The bytes of an uploaded image. */
  image(imageId: string): Buffer | null
  requests(): Array<MockTeamsRequest>
}

/**
 * A server with only the account on it, signed in as user 1000 until
 * `revoke`. The methods ending in `As` act as another person.
 */
export declare class NativeMockTelegramServer {
  static start(): Promise<NativeMockTelegramServer>
  /** For a sign-in's `mockAddress`. */
  get address(): string
  /** The account's finished sign-in. */
  get session(): string
  get apiId(): number
  get apiHash(): string
  get phone(): string
  /** The code every sign-in gets. */
  get code(): string
  get signedIn(): boolean
  /** Later sign-ins need this password too. */
  setPassword(password: string): void
  /** Adds a person and the chat with them, `u<id>`. */
  addUser(id: number, name: string): void
  /** `g<id>` makes a small group, `c<id>` a large one. */
  addGroup(chatId: string, title: string, members: Array<number>): void
  arrange(chatId: string, pinned: boolean, archived: boolean, muted: boolean): void
  /** Returns the message's id. The account itself is user 1000. */
  postAs(userId: number, chatId: string, text: string): number
  shareFileAs(userId: number, chatId: string, name: string, mimeType: string, data: Buffer): number
  edit(chatId: string, messageId: number, text: string): void
  delete(chatId: string, messageId: number): void
  typeAs(userId: number, chatId: string): void
  /** Oldest first. */
  messages(chatId: string): Array<MockTelegramMessage>
  readUpTo(chatId: string): number
  /** How often the account showed as typing. */
  typingCount(chatId: string): number
  /** Ends the sign-in, as from the list of devices on a phone. */
  revoke(): void
  /**
   * Answers the next call of a method, such as `messages.sendMessage`,
   * with a Telegram error.
   */
  refuseNext(method: string, status: number, name: string): void
  /** Cuts every connection. */
  dropConnection(): void
  /**
   * Waits until the account asked `count` times in total where its live
   * events stand, which it does whenever they start.
   */
  connected(count: number): Promise<undefined>
  /** Stops the server. Idempotent. */
  close(): void
}

/** Native-owned continuation: no URL, token or cross-session reconstruction. */
export declare class NativeTeamsIc3Cursor {}

/** Account-pinned IC3 access; connection alone does not establish live authorization. */
export declare class NativeTeamsIc3Session {
  constructor(options: TeamsIc3SessionOptions, credentials: (arg: TeamsIc3CredentialRequest) => Promise<TeamsIc3Credential>)
  /** Pins trusted provider metadata without making a Teams request. */
  connect(credential: TeamsIc3Credential): TeamsIc3Account
  /**
   * Send every request to `server` and take live events from it instead
   * of Teams. Call before `connect`.
   */
  useMockServer(server: NativeMockTeamsServer): void
  dispose(): void
  request(requestId: number, request: TeamsIc3Request, timeoutMs?: number | undefined | null): Promise<TeamsIc3Result>
  /**
   * Stream live events (and notifications, with `options.notify`) to
   * `on_event` until `unwatch`, `dispose` or a `stopped` event. One at a time.
   */
  watch(options: TeamsIc3WatchOptions, onEvent: (arg: TeamsIc3LiveEvent) => void): void
  unwatch(): void
  /** Change the notification policy of the running watch. */
  setNotifyPolicy(policy: TeamsIc3NotifyPolicy): void
  /** Mute or unmute one chat's notifications in this app. */
  setChatMuted(chatId: string, muted: boolean): void
  /** The user opened a chat in this app: clear its notifications. */
  chatViewed(chatId: string): void
  /**
   * Keep `store` in step with this account: live events from `watch` are
   * applied to it, and the sync methods below fill it. Needs `connect`.
   */
  attachStore(store: NativeMessageStore, options?: TeamsIc3SyncOptions | undefined | null): StoreAccount
  /** Refresh the chat list and the history of chats that changed. */
  syncOnce(requestId: number): Promise<TeamsIc3SyncReport>
  /** Read older history of one stored conversation, up to `pages` pages. */
  backfill(requestId: number, conversationId: string, pages: number): Promise<number>
  /** Queue a text message for `flushOutbox`; stored before any network call. */
  queueSend(conversationId: string, text: string): Promise<StoredOutboxItem>
  /** Send what is queued, oldest first. Not cancellable once started. */
  flushOutbox(requestId: number): Promise<TeamsIc3FlushReport>
  /** The user chose to send a failed or unknown item again. */
  retrySend(localId: string): Promise<undefined>
  /** The user dropped a queued item. */
  discardSend(localId: string): Promise<undefined>
  cancel(requestId: number): void
}

export declare class NativeTelegramSignIn {
  static start(options: TelegramSignInOptions): Promise<NativeTelegramSignIn>
  /** Where the code went. */
  get codeSent(): 'app' | 'sms' | 'call' | 'email'
  code(code: string): Promise<TelegramSignInStep>
  password(password: string): Promise<TelegramSignInStep>
  /** Gives the sign-in up. Idempotent. */
  close(): void
}

export interface MessageStoreOptions {
  /** Directory the store owns; created if missing. */
  directory: string
  /** Default 90. */
  maxAgeDays?: number
  /** Default 1 GiB. */
  maxBytes?: number
}

export interface MessagingOutboundMedia {
  bytes: Buffer
  filename: string
  mimeType: string
  caption?: string
}

export type MessagingSessionEvent =
  | { kind: 'messageAdded', message: StoredMessage }
  | { kind: 'messageEdited', message: StoredMessage }
  | { kind: 'messageDeleted', conversationId: string, messageId: string }
  | { kind: 'typing', conversationId: string, userId: string }
  | { kind: 'changed', conversationId: string }
  | { kind: 'refreshed' }
  | { kind: 'notify', notification: SessionNotification, totalUnread: number }
  | { kind: 'retract', conversationId: string, messageId: string, totalUnread: number }
  | { kind: 'clear', conversationId: string, totalUnread: number }
  | { kind: 'status', state: SessionState }

export interface MockSlackMessage {
  /** The message id. */
  ts: string
  userId?: string
  text: string
  /** The first message of its thread. */
  threadTs?: string
  fileNames: Array<string>
  /** Slack emoji names. */
  reactions: Array<string>
}

export interface MockTeamsMessage {
  id: string
  /** The sender's user id. */
  fromUserId?: string
  content: string
  messageType: string
  rootMessageId?: string
  deleted: boolean
  edited: boolean
  imageIds: Array<string>
  /** The `properties.mentions` JSON the client sent. */
  mentionsJson?: string
}

export interface MockTeamsRequest {
  method: string
  /** The endpoint, e.g. `PostMessage`; `None` for an unknown one. */
  route?: string
  status: number
}

export interface MockTelegramMessage {
  id: number
  fromSelf: boolean
  text: string
  /** The message this one answers. */
  replyTo?: number
  hasFile: boolean
  reactions: Array<string>
}

export interface NativeMessagingEvent {
  generation: number
  kind: string
  message?: NativeMessagingMessage
  status?: MessagingConnectorStatus
  pairing?: MessagingPairingChallenge
  error?: MessagingFailure
}

export interface NativeMessagingMessage {
  conversationId: string
  messageId: string
  replyToId?: string
  text: string
  senderName?: string
  senderId?: string
  images: Array<NativeMessagingImage>
  /** Provider metadata serialized as JSON; never media keys or credentials. */
  rawJson?: string
}

export interface NativeWhatsAppConnectorOptions {
  sessionDir: string
  deviceName?: string
  receiveImages?: boolean
  printQr?: boolean
}

export interface SessionAccount {
  provider: string
  userId: string
  displayName?: string
  workspaceId?: string
  /** Untrusted provider text. */
  workspaceName?: string
}

export interface SessionDraft {
  /** Plain text. */
  text: string
  mentions?: Array<SessionMention>
  /** Answers this message, in its thread where the network has threads. */
  replyTo?: string
  files?: Array<SessionFile>
}

export interface SessionFile {
  data: Buffer
  filename: string
  mimeType: string
}

export interface SessionMention {
  userId: string
  displayName: string
}

/** Newest first. */
export interface SessionMessagePage {
  messages: Array<StoredMessage>
  /** Pass it back for the next older page. */
  next?: string
}

/** One notification to show, replacing any earlier one of the conversation. */
export interface SessionNotification {
  conversationId: string
  messageId: string
  /** The chat's or channel's name. Untrusted provider text. */
  title?: string
  sender?: string
  /** One plain line, at most 140 characters. Untrusted provider text. */
  preview: string
  /** `direct`, `mention`, `reply` or `group`. */
  reason: string
  /** Unread messages in the conversation, this one included. */
  unread: number
  atMs?: number
}

export interface SessionNotifyPolicy {
  /**
   * `all`, `mentionsAndReplies` (default) or `off`, for group chats.
   * Direct messages always notify.
   */
  groups?: string
  /** The same choices for channels. */
  channels?: string
  /** Keep counting unread messages but notify nothing. */
  doNotDisturb?: boolean
}

export interface SessionState {
  /** The network refused the sign-in: connect again with a new one. */
  signedOut: boolean
  /** Live events are arriving. */
  live: boolean
}

/** Tokens: never log this. */
export interface SlackSessionOptions {
  /** `xoxp-` (acts as the person) or `xoxb-` (as the app's bot). */
  token: string
  /** `xapp-` with `connections:write`, for live events. */
  appToken?: string
  /** Another address for the Web API: HTTPS, or HTTP on loopback for a mock. */
  baseUrl?: string
  notify?: SessionNotifyPolicy
  /** Conversations muted in the app. */
  muted?: Array<string>
}

export interface StoreAccount {
  provider: string
  userId: string
}

export interface StoredAttachment {
  /** Opaque id for downloading the item, when the network can. */
  id?: string
  /** image, video, audio, file, sticker or link. */
  kind: string
  name?: string
  mimeType?: string
  size?: number
  /** HTTPS link to open the item; untrusted provider text. */
  link?: string
}

export interface StoredConversation {
  id: string
  /** direct, group, meeting, channel, thread or self. */
  kind: string
  title?: string
  unread?: boolean
  unreadCount?: number
  readUpTo?: string
  lastActivityMs?: number
  lastMessage?: StoredMessage
  muted?: boolean
  pinned?: boolean
}

/** One stored message. Text and HTML are untrusted provider content. */
export interface StoredMessage {
  id: string
  conversationId: string
  authorId?: string
  authorName?: string
  fromSelf: boolean
  sentAtMs: number
  editedAtMs?: number
  deleted: boolean
  text: string
  html?: string
  replyTo?: string
  /** Replies in the message's thread, when the network says so. */
  replyCount?: number
  attachments: Array<StoredAttachment>
  reactions?: Array<StoredReaction>
}

/** Which messages to read: the newest, or next to a position. Newest first. */
export interface StoredMessagesQuery {
  limit: number
  beforeMs?: number
  beforeId?: string
  afterMs?: number
  afterId?: string
}

export interface StoredOutboxItem {
  localId: string
  conversationId: string
  text: string
  createdAtMs: number
  attempts: number
  /**
   * pending, sending, sent, failed or unknown. failed and unknown wait for
   * the user (retry or discard).
   */
  state: string
  sentMessageId?: string
  errorCode?: string
}

export interface StoredReaction {
  key: string
  userIds: Array<string>
}

export interface StoredSearchHit {
  conversationId: string
  messageId: string
  sentAtMs: number
  snippet: string
  /** `[start, end)` character offsets in `snippet`. */
  highlights: Array<Array<number>>
}

export interface TeamsIc3Account {
  tenantId: string
  userId: string
}

/** A shared file or an inline image. Names and links are untrusted provider text. */
export interface TeamsIc3Attachment {
  /** `image` or `file`. */
  kind: string
  name?: string
  /** Lower-case file extension Teams reports. */
  fileType?: string
  /** HTTPS link that opens the file in Teams, OneDrive or SharePoint. */
  url?: string
  /** Media-service object id of an inline image. */
  objectId?: string
  /** Id for the `downloadImage` request (inline images only). */
  attachmentId?: string
}

export interface TeamsIc3Chat {
  chatId: string
  kind: string
  /** Chat topic. Untrusted provider text; one-on-one chats usually have none. */
  title?: string
  /** RFC 3339 time of the newest message or the chat's last update. */
  lastActivity?: string
  /** The account's read position: messages up to this id are read. */
  readUpTo?: string
  /** True when the newest message is from someone else and after `readUpTo`. */
  unread?: boolean
  /** Newest user message, when IC3 includes it. */
  lastMessage?: TeamsIc3Message
}

export interface TeamsIc3ChatPage {
  items: Array<TeamsIc3Chat>
  next?: NativeTeamsIc3Cursor
  rawCount: number
}

export type TeamsIc3Content =
  | { type: 'text', value: string }
  | { type: 'html', value: string }

/** Trusted provider metadata. Tokens remain transient; this is not JWT validation. */
export interface TeamsIc3Credential {
  token: string
  expiresAtMs: number
  tenantId: string
  userId: string
  displayName?: string
}

export interface TeamsIc3CredentialRequest {
  requestId: number
  purpose: string
  forceRefresh: boolean
}

export interface TeamsIc3FlushReport {
  sent: number
  waiting: number
  needsUser: number
}

export interface TeamsIc3HistoryPage {
  items: Array<TeamsIc3Message>
  next?: NativeTeamsIc3Cursor
  rawCount: number
}

/** An image shown inline: PNG, JPEG, GIF or WebP, at most 10 MB. */
export interface TeamsIc3Image {
  data: Buffer
  filename: string
  mimeType: string
}

export type TeamsIc3LiveEvent =
  | { kind: 'messageAdded', message: TeamsIc3Message }
  | { kind: 'messageEdited', message: TeamsIc3Message }
  | { kind: 'messageDeleted', chatId: string, messageId: string }
  | { kind: 'typing', chatId: string, userId: string }
  | { kind: 'read', chatId: string, messageId: string }
  | { kind: 'changed', chatId: string, rootMessageId?: string }
  | { kind: 'reconcile', reason: string }
  | { kind: 'notify', notification: TeamsIc3Notification, totalUnread: number }
  | { kind: 'retract', chatId: string, messageId: string, totalUnread: number }
  | { kind: 'clear', chatId: string, totalUnread: number }
  | { kind: 'stopped', reason: string }

/**
 * A person to link in the message: the first `@displayName` in the text,
 * or in front of it when the text does not name them.
 */
export interface TeamsIc3Mention {
  userId: string
  displayName: string
}

export interface TeamsIc3Message {
  chatId: string
  chatKind?: string
  rootMessageId?: string
  /** The chat message this one quotes in reply. */
  quotedMessageId?: string
  messageId: string
  createdAt: string
  modifiedAt: string
  deleted: boolean
  authorKind: string
  authorId?: string
  /** Sender's display name, when IC3 includes it. Untrusted provider text. */
  senderName?: string
  text: string
  textTruncated: boolean
  untrustedHtml?: string
  htmlTruncated: boolean
  mentionedUserIds?: Array<string>
  /** Shared files and inline images (metadata only). */
  attachments: Array<TeamsIc3Attachment>
  /** Reactions and who added them; absent when unknown. */
  reactions?: Array<TeamsIc3Reaction>
}

/** One notification to show, replacing any earlier one for the same chat. */
export interface TeamsIc3Notification {
  chatId: string
  messageId: string
  /** Chat topic when known. Untrusted provider text. */
  title?: string
  sender?: string
  /** One plain line, at most 140 characters. Untrusted provider text. */
  preview: string
  /** `direct`, `mention`, `reply` or `group`. */
  reason: string
  /** Unread messages in this chat, this one included. */
  unread: number
  at?: string
}

export interface TeamsIc3NotifyPolicy {
  /** `all`, `mentionsAndReplies` (default) or `off`. Direct messages always notify. */
  groups?: string
  /** Keep counting unread messages but notify nothing. */
  doNotDisturb?: boolean
}

/** The message a chat reply quotes, as the caller has it. */
export interface TeamsIc3Quote {
  messageId: string
  authorId?: string
  authorName: string
  /** Plain text; shortened to a preview. */
  preview: string
}

export interface TeamsIc3Reaction {
  key: string
  userIds: Array<string>
}

export type TeamsIc3Request =
  | { kind: 'listChats', cursor?: NativeTeamsIc3Cursor }
  | { kind: 'readMessages', conversationId: string, threadRootId?: string, cursor?: NativeTeamsIc3Cursor }
  | { kind: 'sendMessage', conversationId: string, threadRootId?: string, content: TeamsIc3Content, mentions?: Array<TeamsIc3Mention>, quote?: TeamsIc3Quote, /** Uploaded first; up to 10. */
  images?: Array<TeamsIc3Image> }
  | { kind: 'setReaction', conversationId: string, messageId: string, reaction: string }
  | { kind: 'editMessage', conversationId: string, messageId: string, content: TeamsIc3Content, mentions?: Array<TeamsIc3Mention> }
  | { kind: 'deleteMessage', conversationId: string, messageId: string }
  | { kind: 'removeReaction', conversationId: string, messageId: string, reaction: string }
  | { kind: 'sendTyping', conversationId: string }
  | { kind: 'markRead', conversationId: string, upToMessageId: string }
  | { kind: 'downloadImage', attachmentId: string, /** Default and maximum 16 MB. */
  maxBytes?: number }

export type TeamsIc3Result =
  | { kind: 'chats', page: TeamsIc3ChatPage }
  | { kind: 'messages', page: TeamsIc3HistoryPage }
  | { kind: 'sent', messageId: string }
  | { kind: 'reactionSet' }
  | { kind: 'messageEdited' }
  | { kind: 'messageDeleted' }
  | { kind: 'reactionRemoved' }
  | { kind: 'typingSent' }
  | { kind: 'readMarked' }
  | { kind: 'imageDownloaded', data: Buffer }

export interface TeamsIc3SessionOptions {
  region: string
  timeoutMs?: number
}

export interface TeamsIc3SyncOptions {
  /** Chat list pages per sync (default 10). */
  conversationPages?: number
  /** History pages per changed chat per sync (default 2). */
  historyPages?: number
}

export interface TeamsIc3SyncReport {
  conversations: number
  messages: number
  /** Chats still waiting for a history sync. */
  pending: number
}

export interface TeamsIc3WatchOptions {
  /** Turns on notifications. Without it the watch only streams live events. */
  notify?: TeamsIc3NotifyPolicy
}

/** How the account's list of devices names this app. */
export interface TelegramDevice {
  name: string
  appVersion: string
}

/** A finished sign-in: never log this. */
export interface TelegramSessionOptions {
  /** What `NativeTelegramSignIn` ended with. */
  session: string
  device: TelegramDevice
  notify?: SessionNotifyPolicy
  /** Conversations muted in the app. */
  muted?: Array<string>
  /** Conversations the app keeps loud, even where Telegram has them muted. */
  unmuted?: Array<string>
}

/** Never log this. */
export interface TelegramSignInOptions {
  /** Names the app, with `apiHash`: from my.telegram.org. */
  apiId: number
  apiHash: string
  /** With the country code, such as `+44...`. */
  phone: string
  device: TelegramDevice
  /** A mock server's `address`. */
  mockAddress?: string
}

/** Never log this. */
export interface TelegramSignInStep {
  /**
   * The finished sign-in, which reads and writes as the person: keep it in
   * the system's secret store. Missing while the account's password is.
   */
  session?: string
  /** The person's own hint for the password. */
  passwordHint?: string
}
