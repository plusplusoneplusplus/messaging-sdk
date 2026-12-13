import { loadNativeAddon, NativeAddonLoadError, REBUILD_HINT } from './loader';
import { decodeMessagingError } from './messaging';
import type * as Bindings from './native-bindings';

export type MessageStoreOptions = Bindings.MessageStoreOptions;
export type StoreAccount = Readonly<Bindings.StoreAccount>;
export type StoredConversation = Readonly<Bindings.StoredConversation>;
export type StoredMessage = Readonly<Bindings.StoredMessage>;
export type StoredSearchHit = Readonly<Bindings.StoredSearchHit>;
export type StoredOutboxItem = Readonly<Bindings.StoredOutboxItem>;
export type StoredMessagesQuery = Bindings.StoredMessagesQuery;

type StoreAddon = Pick<typeof Bindings, 'NativeMessageStore'>;
export function loadNativeStore(): StoreAddon {
    const addon = loadNativeAddon() as Partial<StoreAddon>;
    const store = addon.NativeMessageStore;
    if (typeof store !== 'function'
        || !['conversations', 'messages', 'search', 'outbox', 'wipe', 'enforceRetention', 'sizeBytes']
            .every(method => typeof Reflect.get(store.prototype, method) === 'function')) {
        throw new NativeAddonLoadError(`messaging-sdk: missing message store capability. ${REBUILD_HINT}`);
    }
    return { NativeMessageStore: store };
}

/**
 * The local message store: one SQLite file in a directory the app owns.
 * Reads only; a session's `attachStore` keeps it in step with the network.
 * Message text is untrusted provider content and must not be logged.
 */
export class MessageStore {
    /** @internal The native handle a session attaches to. */
    readonly native: Bindings.NativeMessageStore;

    constructor(options: MessageStoreOptions) {
        try { this.native = new (loadNativeStore().NativeMessageStore)(options); }
        catch (error) { decodeMessagingError(error); }
    }

    /** Most recent activity first. */
    async conversations(account: StoreAccount, limit = 200): Promise<StoredConversation[]> {
        try { return await this.native.conversations(account, limit); } catch (error) { return decodeMessagingError(error); }
    }

    /** Newest first: the latest messages, or next to a position. */
    async messages(account: StoreAccount, conversationId: string, query: StoredMessagesQuery = { limit: 50 }): Promise<StoredMessage[]> {
        try { return await this.native.messages(account, conversationId, query); } catch (error) { return decodeMessagingError(error); }
    }

    /** Case-insensitive search over text, sender names and file names; newest first. */
    async search(account: StoreAccount, text: string, options: { conversationId?: string; limit?: number } = {}): Promise<StoredSearchHit[]> {
        try { return await this.native.search(account, text, options.conversationId, options.limit ?? 50); }
        catch (error) { return decodeMessagingError(error); }
    }

    /** Queued sends, oldest first. */
    async outbox(account: StoreAccount): Promise<StoredOutboxItem[]> {
        try { return await this.native.outbox(account); } catch (error) { return decodeMessagingError(error); }
    }

    /** Remove everything stored for the account (sign-out). */
    async wipe(account: StoreAccount): Promise<void> {
        try { await this.native.wipe(account); } catch (error) { decodeMessagingError(error); }
    }

    /** Apply the age and size limits now; returns how many messages were removed. */
    enforceRetention(): number {
        try { return this.native.enforceRetention(); } catch (error) { return decodeMessagingError(error); }
    }

    sizeBytes(): number {
        try { return this.native.sizeBytes(); } catch (error) { return decodeMessagingError(error); }
    }

    /** Release the file. Later calls fail with `Closed`; a session still attached keeps it open until disposed. */
    close(): void {
        this.native.close();
    }
}
