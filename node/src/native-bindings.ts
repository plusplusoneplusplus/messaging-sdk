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

/** Native-owned continuation: no URL, token or cross-session reconstruction. */
export declare class NativeTeamsIc3Cursor {}

/** Account-pinned IC3 access; connection alone does not establish live authorization. */
export declare class NativeTeamsIc3Session {
  constructor(options: TeamsIc3SessionOptions, credentials: (arg: TeamsIc3CredentialRequest) => Promise<TeamsIc3Credential>)
  /** Pins trusted provider metadata without making a Teams request. */
  connect(credential: TeamsIc3Credential): TeamsIc3Account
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
  cancel(requestId: number): void
}

export interface MessagingOutboundMedia {
  bytes: Buffer
  filename: string
  mimeType: string
  caption?: string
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

export interface TeamsIc3HistoryPage {
  items: Array<TeamsIc3Message>
  next?: NativeTeamsIc3Cursor
  rawCount: number
}

export type TeamsIc3LiveEvent =
  | { kind: 'messageAdded', message: TeamsIc3Message }
  | { kind: 'messageEdited', message: TeamsIc3Message }
  | { kind: 'messageDeleted', chatId: string, messageId: string }
  | { kind: 'typing', chatId: string, userId: string }
  | { kind: 'changed', chatId: string, rootMessageId?: string }
  | { kind: 'reconcile', reason: string }
  | { kind: 'notify', notification: TeamsIc3Notification, totalUnread: number }
  | { kind: 'retract', chatId: string, messageId: string, totalUnread: number }
  | { kind: 'clear', chatId: string, totalUnread: number }
  | { kind: 'stopped', reason: string }

export interface TeamsIc3Message {
  chatId: string
  chatKind?: string
  rootMessageId?: string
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

export interface TeamsIc3Reaction {
  key: string
  userIds: Array<string>
}

export type TeamsIc3Request =
  | { kind: 'listChats', cursor?: NativeTeamsIc3Cursor }
  | { kind: 'readMessages', conversationId: string, threadRootId?: string, cursor?: NativeTeamsIc3Cursor }
  | { kind: 'sendMessage', conversationId: string, threadRootId?: string, content: TeamsIc3Content }
  | { kind: 'setReaction', conversationId: string, messageId: string, reaction: string }
  | { kind: 'editMessage', conversationId: string, messageId: string, content: TeamsIc3Content }
  | { kind: 'deleteMessage', conversationId: string, messageId: string }
  | { kind: 'removeReaction', conversationId: string, messageId: string, reaction: string }
  | { kind: 'sendTyping', conversationId: string }
  | { kind: 'markRead', conversationId: string, upToMessageId: string }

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

export interface TeamsIc3SessionOptions {
  region: string
  timeoutMs?: number
}

export interface TeamsIc3WatchOptions {
  /** Turns on notifications. Without it the watch only streams live events. */
  notify?: TeamsIc3NotifyPolicy
}
