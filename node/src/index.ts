/**
 * Node bindings for messaging-sdk: the Teams IC3 session, the WhatsApp
 * messaging connector, the local message store and the messaging session
 * (Slack, Telegram).
 *
 * The native code is the `messaging-node` crate in this folder. A host addon
 * that links it hands its module over with {@link configureNativeAddon};
 * otherwise the standalone binary from `npm run build:native` is used.
 */

export { configureNativeAddon, NativeAddonLoadError, nativeBinaryName, nativeTriple } from './loader';
export type { NativeAddon } from './loader';
export { loadNativeMessaging, MessagingError, WhatsAppConnector } from './messaging';
export { loadNativeStore, MessageStore } from './store';
export type {
    MessageStoreOptions, StoreAccount, StoredConversation, StoredMessage, StoredMessagesQuery,
    StoredOutboxItem, StoredSearchHit,
} from './store';
export { loadNativeSession, MessagingSession, startMockSlackServer, startMockTelegramServer, TelegramSignIn } from './session';
export type {
    MessagingSessionEvent, MockSlackMessage, MockSlackServer, MockTelegramMessage, MockTelegramServer,
    SessionAccount, SessionDraft, SessionMessagePage,
    SessionNotification, SessionNotifyPolicy, SessionState, SlackSessionOptions,
    TelegramDevice, TelegramSessionOptions, TelegramSignInOptions, TelegramSignInStep,
} from './session';
export type {
    ConnectorStatus, MessagingConnector, MessagingConnectorOptions, MessagingRequestOptions,
    MessagingSendOptions, MessagingMention, MessagingTarget, MessagingOutboundMedia,
    MessagingInboundMessage, MessagingInboundImage, ImageDownloadOptions,
    MessagingPairingChallenge, MessagingWhatsAppMetadata, MessagingErrorCode, MessagingDelivery, WhatsAppConnectorOptions,
} from './messaging';
export { decodeNativeTeamsError, loadNativeTeams, MockTeamsServer, NativeTeamsError, TeamsIc3Session } from './teams';
export type { MockTeamsMessage, MockTeamsRequest } from './teams';
export type {
    NativeTeamsDelivery, NativeTeamsErrorCode, TeamsIc3Account, TeamsIc3SessionOptions,
    TeamsIc3Credential, TeamsIc3CredentialProvider, TeamsIc3Request, TeamsIc3Result,
    TeamsIc3Chat, TeamsIc3Cursor, TeamsIc3Message, TeamsIc3Page,
    TeamsIc3LiveEvent, TeamsIc3Notification, TeamsIc3NotifyPolicy, TeamsIc3WatchOptions,
    TeamsIc3SyncOptions, TeamsIc3SyncReport, TeamsIc3FlushReport,
} from './teams';
