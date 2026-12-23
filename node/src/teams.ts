import { loadNativeAddon, NativeAddonLoadError, REBUILD_HINT } from './loader';
import type * as Bindings from './native-bindings';
import type { MessageStore, StoreAccount, StoredOutboxItem } from './store';

export type TeamsIc3Account = Readonly<Bindings.TeamsIc3Account>;
export type TeamsIc3Credential = Bindings.TeamsIc3Credential;
export interface TeamsIc3CredentialProvider {
    getCredential(request: { purpose: 'read' | 'write'; forceRefresh: boolean; signal: AbortSignal }): Promise<TeamsIc3Credential>;
}
export type TeamsIc3SessionOptions = Omit<Bindings.TeamsIc3SessionOptions, 'region'> & {
    region: 'amer' | 'emea' | 'apac';
    credentials: TeamsIc3CredentialProvider;
    /** For tests: send every request to this in-memory Teams instead. */
    mockServer?: MockTeamsServer;
};
export type TeamsIc3Cursor = Bindings.NativeTeamsIc3Cursor;
export type TeamsIc3Chat = Readonly<Bindings.TeamsIc3Chat>;
export type TeamsIc3Message = Readonly<Bindings.TeamsIc3Message>;
export type TeamsIc3Request = Bindings.TeamsIc3Request;
/** Which result each request kind resolves to. */
interface TeamsIc3ResultKinds {
    listChats: 'chats';
    readMessages: 'messages';
    sendMessage: 'sent';
    setReaction: 'reactionSet';
    editMessage: 'messageEdited';
    deleteMessage: 'messageDeleted';
    removeReaction: 'reactionRemoved';
    sendTyping: 'typingSent';
    markRead: 'readMarked';
    downloadImage: 'imageDownloaded';
}
export type TeamsIc3Result<K extends TeamsIc3Request['kind']> = Extract<Bindings.TeamsIc3Result, {
    kind: TeamsIc3ResultKinds[K];
}>;

/** Request kinds that change provider state; an interrupted one may have been delivered. */
const writeKinds: ReadonlySet<TeamsIc3Request['kind']> = new Set<TeamsIc3Request['kind']>([
    'sendMessage', 'setReaction', 'editMessage', 'deleteMessage', 'removeReaction', 'sendTyping', 'markRead',
]);
export type TeamsIc3LiveEvent = Bindings.TeamsIc3LiveEvent;
export type TeamsIc3Notification = Readonly<Bindings.TeamsIc3Notification>;
export type TeamsIc3NotifyPolicy = {
    groups?: 'all' | 'mentionsAndReplies' | 'off';
    doNotDisturb?: boolean;
};
export type TeamsIc3WatchOptions = { notify?: TeamsIc3NotifyPolicy };
export type TeamsIc3SyncOptions = Bindings.TeamsIc3SyncOptions;
export type TeamsIc3SyncReport = Readonly<Bindings.TeamsIc3SyncReport>;
export type TeamsIc3FlushReport = Readonly<Bindings.TeamsIc3FlushReport>;
export type TeamsIc3Page<T> = Readonly<{ items: readonly T[]; next?: TeamsIc3Cursor; rawCount: number }>;

export type NativeTeamsDelivery = 'NotAttempted' | 'Rejected' | 'Unknown';

const errorCodes = [
    'Configuration', 'Unsupported', 'InvalidTarget', 'Authentication', 'Permission',
    'NotFound', 'RateLimited', 'Rejected', 'Protocol', 'UnsafeCursor', 'Limit',
    'Cancelled', 'Closed', 'Timeout', 'Network',
] as const;
export type NativeTeamsErrorCode = typeof errorCodes[number];

export class NativeTeamsError extends Error {
    override readonly name = 'NativeTeamsError';
    constructor(
        readonly code: NativeTeamsErrorCode,
        readonly delivery: NativeTeamsDelivery = 'NotAttempted',
        readonly status?: number,
        readonly retryAfterMs?: number,
    ) {
        super(`Teams operation failed: ${code} (${delivery}).`);
    }
}

export function decodeNativeTeamsError(error: unknown): never {
    if (error instanceof NativeAddonLoadError || error instanceof NativeTeamsError) throw error;
    const match = /^\[teams-sdk:([A-Za-z]+):(NotAttempted|Rejected|Unknown):(\d{3})?:(\d+)?\]/
        .exec(error instanceof Error ? error.message : '');
    if (match && errorCodes.includes(match[1] as NativeTeamsErrorCode)) {
        throw new NativeTeamsError(
            match[1] as NativeTeamsErrorCode,
            match[2] as NativeTeamsDelivery,
            match[3] ? Number(match[3]) : undefined,
            match[4] ? Number(match[4]) : undefined,
        );
    }
    // An unclassified failure cannot establish that a write was not dispatched.
    throw new NativeTeamsError('Protocol', 'Unknown');
}

type TeamsAddon = Pick<typeof Bindings, 'NativeTeamsIc3Session'> & Partial<Pick<typeof Bindings, 'NativeMockTeamsServer'>>;
export function loadNativeTeams(): TeamsAddon {
    const addon = loadNativeAddon() as Partial<TeamsAddon>;
    const session = addon.NativeTeamsIc3Session;
    if (typeof session !== 'function'
        || !['connect', 'request', 'cancel', 'dispose', 'watch', 'unwatch', 'setNotifyPolicy', 'setChatMuted', 'chatViewed'].every(method => typeof Reflect.get(session.prototype, method) === 'function')) {
        throw new NativeAddonLoadError(`messaging-sdk: missing IC3 session capability. ${REBUILD_HINT}`);
    }
    return { NativeTeamsIc3Session: session, NativeMockTeamsServer: addon.NativeMockTeamsServer };
}

export type MockTeamsMessage = Readonly<Bindings.MockTeamsMessage>;
export type MockTeamsRequest = Readonly<Bindings.MockTeamsRequest>;

/**
 * An in-memory Teams chat service for tests, with real state (people, chats,
 * messages, reactions, read positions, images). Pass it as a session's
 * `mockServer`; the session's requests then go here, and its `watch` gets
 * live events from it: new, edited and deleted messages, typing and read
 * positions, with dropped connections and resyncs on demand.
 */
export class MockTeamsServer {
    /** @internal */
    readonly native: Bindings.NativeMockTeamsServer;
    constructor(userId: string, displayName: string) {
        const Native = loadNativeTeams().NativeMockTeamsServer;
        if (!Native) throw new NativeAddonLoadError(`messaging-sdk: missing mock Teams server. ${REBUILD_HINT}`);
        this.native = new Native(userId, displayName);
    }
    addUser(userId: string, displayName: string): void { this.native.addUser(userId, displayName); }
    /** Create a chat with the account and `members`; returns its id. */
    createChat(kind: 'oneOnOne' | 'group' | 'meeting', topic: string | undefined, members: string[]): string {
        return this.native.createChat(kind, topic, members);
    }
    /** Post `html` as another person; returns the message id. */
    postAs(userId: string, chatId: string, html: string): string { return this.native.postAs(userId, chatId, html); }
    reactAs(userId: string, chatId: string, messageId: string, key: string): void { this.native.reactAs(userId, chatId, messageId, key); }
    /** Edit another person's own message, as if they changed it in Teams. */
    editAs(userId: string, chatId: string, messageId: string, html: string): void { this.native.editAs(userId, chatId, messageId, html); }
    /** Delete another person's own message, as if they deleted it in Teams. */
    deleteAs(userId: string, chatId: string, messageId: string): void { this.native.deleteAs(userId, chatId, messageId); }
    /** Show another person typing. */
    typingAs(userId: string, chatId: string): void { this.native.typingAs(userId, chatId); }
    /** The account read the chat up to `messageId` on another device. */
    readElsewhere(chatId: string, messageId: string): void { this.native.readElsewhere(chatId, messageId); }
    /** Drop every live connection; changes until the watch registers again are not sent. */
    dropConnections(): void { this.native.dropConnections(); }
    /** Refuse the next `count` live connection attempts. */
    refuseConnections(count: number): void { this.native.refuseConnections(count); }
    /** Tell live connections that events were lost on the service side. */
    loseEvents(): void { this.native.loseEvents(); }
    /** Live connections registered for events. */
    connections(): number { return this.native.connections(); }
    /** Answer the next request with `status` instead of doing it. */
    failNext(status: number, retryAfterSeconds?: number): void { this.native.failNext(status, retryAfterSeconds); }
    /** Every request fails with 401 from now on. */
    signOut(): void { this.native.signOut(); }
    /** A chat's messages, oldest first. */
    messages(chatId: string): MockTeamsMessage[] { return this.native.messages(chatId); }
    readPosition(chatId: string): string | undefined { return this.native.readPosition(chatId) ?? undefined; }
    typingCount(chatId: string): number { return this.native.typingCount(chatId); }
    image(imageId: string): Buffer | undefined { return this.native.image(imageId) ?? undefined; }
    requests(): MockTeamsRequest[] { return this.native.requests(); }
}

const WATCH_REQUEST_ID = 0;

/** One account and credential source. Disposing the session leaves the caller-owned provider intact. */
export class TeamsIc3Session {
    private readonly native: Bindings.NativeTeamsIc3Session;
    private readonly lifetime = new AbortController();
    private readonly pending = new Map<number, { signal: AbortSignal; credentialReady: boolean }>();
    private nextId = 0;
    private watching?: { signal: AbortSignal; credentialReady: boolean };
    private stopWatch?: AbortController;

    constructor(private readonly options: TeamsIc3SessionOptions) {
        try {
            if (!options || !['amer', 'emea', 'apac'].includes(options.region)
                || typeof options.credentials?.getCredential !== 'function'
                || (options.timeoutMs !== undefined && (!Number.isInteger(options.timeoutMs)
                    || options.timeoutMs < 100 || options.timeoutMs > 30_000))) throw new NativeTeamsError('Configuration');
            const owner = new WeakRef(this);
            const { mockServer, ...nativeOptions } = options;
            this.native = new (loadNativeTeams().NativeTeamsIc3Session)(nativeOptions, async request => {
                const session = owner.deref();
                // Request id 0 is the live-event watch, which asks for credentials on its own.
                const pending = request.requestId === WATCH_REQUEST_ID ? session?.watching : session?.pending.get(request.requestId);
                const signal = pending?.signal;
                if (!signal || signal.aborted) throw new NativeTeamsError('Cancelled');
                const credential = await session!.options.credentials.getCredential({
                    purpose: request.purpose as 'read' | 'write', forceRefresh: request.forceRefresh, signal,
                });
                signal.throwIfAborted();
                pending!.credentialReady = true;
                return credential;
            });
            if (mockServer) this.native.useMockServer(mockServer.native);
        } catch (error) { decodeNativeTeamsError(error); }
    }

    async connect(signal?: AbortSignal): Promise<TeamsIc3Account> {
        try { return await this.run(async (_id, signal) => {
            const credential = await this.options.credentials.getCredential({ purpose: 'read', forceRefresh: false, signal })
                .catch(() => { throw new NativeTeamsError('Authentication'); });
            signal.throwIfAborted();
            return this.native.connect(credential);
        }, { signal }); }
        catch (error) { this.dispose(); throw error; }
    }

    request<K extends TeamsIc3Request['kind']>(request: TeamsIc3Request & { kind: K }, options: {
        signal?: AbortSignal; timeoutMs?: number;
    } = {}): Promise<TeamsIc3Result<K>> {
        return this.run(id => this.native.request(id, request, options.timeoutMs), options,
            writeKinds.has(request.kind)) as Promise<TeamsIc3Result<K>>;
    }

    private async run<T>(dispatch: (id: number, signal: AbortSignal) => Promise<T> | T, options: { signal?: AbortSignal; timeoutMs?: number }, write = false): Promise<T> {
        const timeout = options.timeoutMs ?? this.options.timeoutMs ?? 30_000;
        if (!Number.isInteger(timeout) || timeout < 100 || timeout > 300_000) throw new NativeTeamsError('Configuration');
        if (this.lifetime.signal.aborted) throw new NativeTeamsError('Closed');
        const deadline = new AbortController();
        const signal = AbortSignal.any([this.lifetime.signal, deadline.signal, ...(options.signal ? [options.signal] : [])]);
        if (this.nextId >= 0xffff_ffff) throw new NativeTeamsError('Limit');
        const id = ++this.nextId;
        let dispatched = false;
        const failure = () => new NativeTeamsError(this.lifetime.signal.aborted ? 'Closed' : deadline.signal.aborted ? 'Timeout' : 'Cancelled', write && dispatched && pending.credentialReady ? 'Unknown' : 'NotAttempted');
        let abort = () => {};
        const cancelled = new Promise<never>((_, reject) => {
            abort = () => { this.native.cancel(id); reject(failure()); };
            signal.addEventListener('abort', abort, { once: true });
        });
        const timer = setTimeout(() => deadline.abort(), timeout).unref();
        const pending = { signal, credentialReady: false };
        this.pending.set(id, pending);
        try {
            if (signal.aborted) throw failure();
            const promise = dispatch(id, signal);
            dispatched = true;
            const result = await Promise.race([promise, cancelled]);
            if (signal.aborted) throw failure();
            return result;
        } catch (error) { return decodeNativeTeamsError(error); }
        finally {
            clearTimeout(timer);
            signal.removeEventListener('abort', abort);
            deadline.abort();
            this.pending.delete(id);
        }
    }

    /**
     * Stream live Teams events to `onEvent` until `unwatch`, `dispose` or a
     * `stopped` event. With `options.notify`, also emits `notify`, `retract`
     * and `clear` for new-message notifications. One watch at a time.
     */
    watch(options: TeamsIc3WatchOptions, onEvent: (event: TeamsIc3LiveEvent) => void): void {
        if (this.lifetime.signal.aborted) throw new NativeTeamsError('Closed');
        if (typeof onEvent !== 'function') throw new NativeTeamsError('Configuration');
        const stop = new AbortController();
        const watching = { signal: AbortSignal.any([this.lifetime.signal, stop.signal]), credentialReady: false };
        const previous = { watching: this.watching, stop: this.stopWatch };
        this.watching = watching;
        this.stopWatch = stop;
        try {
            this.native.watch(options ?? {}, event => {
                if (event.kind === 'stopped' && this.watching === watching) {
                    this.watching = undefined;
                    this.stopWatch = undefined;
                }
                try { onEvent(event); } catch { /* a listener failure must not stop the stream */ }
            });
        } catch (error) {
            this.watching = previous.watching;
            this.stopWatch = previous.stop;
            decodeNativeTeamsError(error);
        }
    }

    unwatch(): void {
        this.stopWatch?.abort();
        this.native.unwatch();
    }

    setNotifyPolicy(policy: TeamsIc3NotifyPolicy): void {
        try { this.native.setNotifyPolicy(policy); } catch (error) { decodeNativeTeamsError(error); }
    }

    setChatMuted(chatId: string, muted: boolean): void {
        try { this.native.setChatMuted(chatId, muted); } catch (error) { decodeNativeTeamsError(error); }
    }

    /** The user opened a chat in the app: clears its notifications. */
    chatViewed(chatId: string): void {
        try { this.native.chatViewed(chatId); } catch (error) { decodeNativeTeamsError(error); }
    }

    /**
     * Keep `store` in step with this account: `watch` events are applied to
     * it and the methods below fill it. Call after `connect`; start `watch`
     * first, then `syncOnce`.
     */
    attachStore(store: MessageStore, options: TeamsIc3SyncOptions = {}): StoreAccount {
        try { return this.native.attachStore(store.native, options); } catch (error) { return decodeNativeTeamsError(error); }
    }

    /** Refresh the chat list and the history of chats that changed. */
    syncOnce(options: { signal?: AbortSignal; timeoutMs?: number } = {}): Promise<TeamsIc3SyncReport> {
        return this.run(id => this.native.syncOnce(id), { timeoutMs: 300_000, ...options });
    }

    /** Read older history of one stored conversation; resolves to the messages read. */
    backfill(conversationId: string, pages = 2, options: { signal?: AbortSignal; timeoutMs?: number } = {}): Promise<number> {
        return this.run(id => this.native.backfill(id, conversationId, pages), { timeoutMs: 300_000, ...options });
    }

    /** Queue a text message; it is stored before any network call. */
    async queueSend(conversationId: string, text: string): Promise<StoredOutboxItem> {
        try { return await this.native.queueSend(conversationId, text); } catch (error) { return decodeNativeTeamsError(error); }
    }

    /**
     * Send what is queued, oldest first. Not cancellable once started, so an
     * interrupted send cannot be left half done.
     */
    async flushOutbox(): Promise<TeamsIc3FlushReport> {
        if (this.lifetime.signal.aborted) throw new NativeTeamsError('Closed');
        if (this.nextId >= 0xffff_ffff) throw new NativeTeamsError('Limit');
        const id = ++this.nextId;
        const pending = { signal: this.lifetime.signal, credentialReady: false };
        this.pending.set(id, pending);
        try { return await this.native.flushOutbox(id); } catch (error) { return decodeNativeTeamsError(error); }
        finally { this.pending.delete(id); }
    }

    /** The user chose to send a failed or unknown item again. */
    async retrySend(localId: string): Promise<void> {
        try { await this.native.retrySend(localId); } catch (error) { decodeNativeTeamsError(error); }
    }

    /** The user dropped a queued item. */
    async discardSend(localId: string): Promise<void> {
        try { await this.native.discardSend(localId); } catch (error) { decodeNativeTeamsError(error); }
    }

    dispose(): void { this.lifetime.abort(); this.native.dispose(); }
}
