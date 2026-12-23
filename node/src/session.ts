import { loadNativeAddon, NativeAddonLoadError, REBUILD_HINT } from './loader';
import { decodeMessagingError } from './messaging';
import type * as Bindings from './native-bindings';
import type { MessageStore, StoredConversation, StoredMessage, StoredSearchHit } from './store';

export type MessagingSessionEvent = Bindings.MessagingSessionEvent;
export type SessionAccount = Readonly<Bindings.SessionAccount>;
export type SessionDraft = Bindings.SessionDraft;
export type SessionMessagePage = Bindings.SessionMessagePage;
export type SessionNotification = Bindings.SessionNotification;
export type SessionNotifyPolicy = Bindings.SessionNotifyPolicy;
export type SessionState = Bindings.SessionState;
export type SlackSessionOptions = Bindings.SlackSessionOptions;
export type MockSlackMessage = Bindings.MockSlackMessage;
export type MockTelegramMessage = Bindings.MockTelegramMessage;
export type TelegramDevice = Bindings.TelegramDevice;
export type TelegramSessionOptions = Bindings.TelegramSessionOptions;
export type TelegramSignInOptions = Bindings.TelegramSignInOptions;
export type TelegramSignInStep = Bindings.TelegramSignInStep;

type SessionAddon = Pick<typeof Bindings,
    'NativeMessagingSession' | 'NativeMockSlackServer' | 'NativeMockTelegramServer' | 'NativeTelegramSignIn'>;
export function loadNativeSession(): SessionAddon {
    const { NativeMessagingSession, NativeMockSlackServer, NativeMockTelegramServer, NativeTelegramSignIn } = loadNativeAddon() as Partial<SessionAddon>;
    if (typeof NativeMessagingSession?.connectTelegram !== 'function' || typeof NativeTelegramSignIn?.start !== 'function'
        || typeof NativeMockSlackServer?.start !== 'function' || typeof NativeMockTelegramServer?.start !== 'function') {
        throw new NativeAddonLoadError(`messaging-sdk: missing messaging session capability. ${REBUILD_HINT}`);
    }
    return { NativeMessagingSession, NativeMockSlackServer, NativeMockTelegramServer, NativeTelegramSignIn };
}

/**
 * One signed-in account: chats from the store, channels from the network,
 * live events and notifications. The store may be shared by several sessions.
 * Message text is untrusted provider content and must not be logged. Every
 * method fails with a {@link MessagingError}.
 */
export class MessagingSession {
    private constructor(private readonly native: Bindings.NativeMessagingSession) {}

    /** Checks the tokens with Slack first: a refused one is `Authentication`. */
    static async connectSlack(store: MessageStore, options: SlackSessionOptions, onEvent: (event: MessagingSessionEvent) => void): Promise<MessagingSession> {
        const { NativeMessagingSession } = loadNativeSession();
        try { return new MessagingSession(await NativeMessagingSession.connectSlack(store.native, options, onEvent)); }
        catch (error) { return decodeMessagingError(error); }
    }

    /** `options.session` comes from a {@link TelegramSignIn}. An ended sign-in is `Authentication`. */
    static async connectTelegram(store: MessageStore, options: TelegramSessionOptions, onEvent: (event: MessagingSessionEvent) => void): Promise<MessagingSession> {
        const { NativeMessagingSession } = loadNativeSession();
        try { return new MessagingSession(await NativeMessagingSession.connectTelegram(store.native, options, onEvent)); }
        catch (error) { return decodeMessagingError(error); }
    }

    get account(): SessionAccount { return this.now(n => n.account()); }
    get state(): SessionState { return this.now(n => n.state()); }
    /** Unread messages that count for a badge, since the session started. */
    get totalUnread(): number { return this.now(n => n.totalUnread()); }

    /**
     * `direct`, `group` or `channel`: known for every conversation an event
     * names, and for every one listed or read.
     */
    kind(conversationId: string): string | undefined { return this.now(n => n.kind(conversationId)) ?? undefined; }

    /** Direct and group chats someone has written in, newest activity first. */
    chats(): Promise<StoredConversation[]> { return this.run(n => n.chats()); }
    /** The channels the account is in, by name. */
    channels(): Promise<StoredConversation[]> { return this.run(n => n.channels()); }
    /** Newest first; `page` is the `next` of the page before. */
    messages(conversationId: string, page?: string): Promise<SessionMessagePage> { return this.run(n => n.messages(conversationId, page)); }
    /** A message and the replies to it, oldest first. */
    thread(conversationId: string, rootMessageId: string): Promise<StoredMessage[]> { return this.run(n => n.thread(conversationId, rootMessageId)); }
    /** Returns the new message's id. */
    send(conversationId: string, draft: SessionDraft): Promise<string> { return this.run(n => n.send(conversationId, draft)); }
    edit(conversationId: string, messageId: string, draft: SessionDraft): Promise<void> { return this.run(n => n.edit(conversationId, messageId, draft)); }
    delete(conversationId: string, messageId: string): Promise<void> { return this.run(n => n.delete(conversationId, messageId)); }
    /** An emoji, or the network's name for one. */
    react(conversationId: string, messageId: string, reaction: string): Promise<void> { return this.run(n => n.react(conversationId, messageId, reaction)); }
    setTyping(conversationId: string): Promise<void> { return this.run(n => n.setTyping(conversationId)); }
    /** Moves the read position on the network and clears notifications. */
    markRead(conversationId: string, messageId: string): Promise<void> { return this.run(n => n.markRead(conversationId, messageId)); }
    download(conversationId: string, messageId: string, attachmentId: string, maxBytes: number): Promise<Buffer> {
        return this.run(n => n.download(conversationId, messageId, attachmentId, maxBytes));
    }
    /** Case-insensitive search of the stored chats, newest first. */
    search(text: string, options: { conversationId?: string; limit?: number } = {}): Promise<StoredSearchHit[]> {
        return this.run(n => n.search(text, options.conversationId, options.limit ?? 50));
    }

    /** Clears notifications without telling the network. */
    viewed(conversationId: string): void { this.now(n => n.viewed(conversationId)); }
    /** Mutes or unmutes in this app only; pass the choices again when connecting. */
    setMuted(conversationId: string, muted: boolean): void { this.now(n => n.setMuted(conversationId, muted)); }
    setNotifyPolicy(policy: SessionNotifyPolicy): void { this.now(n => n.setNotifyPolicy(policy)); }

    /**
     * Ends the sign-in on the network: only Telegram has one to end, others
     * are `Unsupported`. {@link close} the session after it.
     */
    signOut(): Promise<void> { return this.run(n => n.signOut()); }

    /**
     * Ends the live connection and lets go of the store; no events follow and
     * later calls fail with `Closed`.
     */
    close(): void { this.native.close(); }

    private now<T>(work: (native: Bindings.NativeMessagingSession) => T): T {
        try { return work(this.native); } catch (error) { return decodeMessagingError(error); }
    }

    private async run<T>(work: (native: Bindings.NativeMessagingSession) => Promise<T>): Promise<T> {
        try { return await work(this.native); } catch (error) { return decodeMessagingError(error); }
    }
}

/**
 * Signs in to a personal Telegram account: Telegram sends a code to the
 * person's other devices, and an account may have a password too.
 */
export class TelegramSignIn {
    private constructor(private readonly native: Bindings.NativeTelegramSignIn) {}

    /** `Invalid` is a wrong phone number, `Configuration` a wrong `apiId` or `apiHash`. */
    static async start(options: TelegramSignInOptions): Promise<TelegramSignIn> {
        const { NativeTelegramSignIn } = loadNativeSession();
        try { return new TelegramSignIn(await NativeTelegramSignIn.start(options)); }
        catch (error) { return decodeMessagingError(error); }
    }

    /** Where the code went; `app` is a Telegram app the person already uses. */
    get codeSent(): 'app' | 'sms' | 'call' | 'email' { return this.native.codeSent; }

    /**
     * No `session` in the answer: the account's password is needed. `Invalid`
     * is a wrong code, `Timeout` an expired one, `NotFound` a number without
     * an account.
     */
    async code(code: string): Promise<TelegramSignInStep> {
        try { return await this.native.code(code); } catch (error) { return decodeMessagingError(error); }
    }

    /** `Invalid` is a wrong password. It is not sent, only a proof of it. */
    async password(password: string): Promise<TelegramSignInStep> {
        try { return await this.native.password(password); } catch (error) { return decodeMessagingError(error); }
    }

    /** Gives the sign-in up. */
    close(): void { this.native.close(); }
}

/**
 * An in-memory Slack workspace for tests, served on loopback: connect with its
 * `baseUrl`, `token` and `appToken`. The account is `U0ME`.
 */
export type MockSlackServer = Bindings.NativeMockSlackServer;
export function startMockSlackServer(): Promise<MockSlackServer> {
    return loadNativeSession().NativeMockSlackServer.start();
}

/**
 * An in-memory Telegram for tests, served on loopback: sign in with its
 * `address`, or connect with its `session`. The account is user 1000.
 */
export type MockTelegramServer = Bindings.NativeMockTelegramServer;
export function startMockTelegramServer(): Promise<MockTelegramServer> {
    return loadNativeSession().NativeMockTelegramServer.start();
}
