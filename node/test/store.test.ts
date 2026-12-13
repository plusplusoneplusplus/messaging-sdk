import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { MessagingError } from '../src/messaging';
import { MessageStore, loadNativeStore } from '../src/store';
import { NativeTeamsError, TeamsIc3Session } from '../src/teams';
import type { TeamsIc3Credential } from '../src/teams';

const tenantId = '11111111-1111-4111-8111-111111111111';
const userId = '22222222-2222-4222-8222-222222222222';
const credential = (): TeamsIc3Credential => ({ token: 'synthetic-token', expiresAtMs: Date.now() + 3600_000, tenantId, userId, displayName: 'Fixture' });
const cleanup: (() => void)[] = [];
afterEach(() => { cleanup.splice(0).forEach(f => f()); });

function store(): MessageStore {
    const directory = mkdtempSync(join(tmpdir(), 'messaging-store-'));
    const value = new MessageStore({ directory });
    cleanup.push(() => { value.close(); rmSync(directory, { recursive: true, force: true }); });
    return value;
}

function session(): TeamsIc3Session {
    const value = new TeamsIc3Session({ region: 'amer', credentials: { getCredential: async () => credential() } });
    cleanup.unshift(() => value.dispose());
    return value;
}

describe('built message store', () => {
    it('exposes the read methods', () => {
        expect(Object.getOwnPropertyNames(loadNativeStore().NativeMessageStore.prototype).sort())
            .toEqual(['close', 'constructor', 'conversations', 'enforceRetention', 'messages', 'outbox', 'search', 'sizeBytes', 'wipe']);
    });
    it('opens an empty store and reads nothing for an unknown account', async () => {
        const value = store();
        const account = { provider: 'teams', userId };
        await expect(value.conversations(account)).resolves.toEqual([]);
        await expect(value.messages(account, 'chat/x')).resolves.toEqual([]);
        await expect(value.search(account, 'hello')).resolves.toEqual([]);
        await expect(value.outbox(account)).resolves.toEqual([]);
        expect(value.enforceRetention()).toBe(0);
        expect(value.sizeBytes()).toBeGreaterThan(0);
        await expect(value.wipe(account)).resolves.toBeUndefined();
    });
    it.each([
        { directory: '' }, { directory: 'x', maxAgeDays: 0 }, { directory: 'x', maxBytes: 1 }, { directory: 'x', maxBytes: NaN },
    ])('rejects invalid options %j', options => {
        expect(() => new MessageStore(options)).toThrow(MessagingError);
    });
    it('rejects invalid reads with typed errors', async () => {
        const value = store();
        const account = { provider: 'teams', userId };
        await expect(value.search(account, '  ')).rejects.toMatchObject({ code: 'Invalid' });
        await expect(value.conversations(account, 0)).rejects.toBeInstanceOf(MessagingError);
        await expect(value.messages(account, 'c', { limit: 10, beforeMs: 1 })).rejects.toMatchObject({ code: 'Invalid' });
    });
    it('fails with Closed after close, and close is idempotent', async () => {
        const value = store();
        value.close();
        value.close();
        await expect(value.outbox({ provider: 'teams', userId })).rejects.toMatchObject({ code: 'Closed' });
        expect(() => value.sizeBytes()).toThrow(MessagingError);
    });
});

describe('store attached to a Teams session', () => {
    it('needs a connected session', () => {
        expect(() => session().attachStore(store())).toThrow(NativeTeamsError);
    });
    it('queues sends in the store without network work and lets the user discard them', async () => {
        const value = session();
        await value.connect();
        const messages = store();
        const account = value.attachStore(messages, { historyPages: 1 });
        expect(account).toEqual({ provider: 'teams', userId });
        const item = await value.queueSend('chat/19%3Aa%40thread.v2', 'hello');
        expect(item).toMatchObject({ state: 'pending', text: 'hello', attempts: 0 });
        await expect(messages.outbox(account)).resolves.toMatchObject([{ localId: item.localId, state: 'pending' }]);
        await expect(value.retrySend(item.localId)).rejects.toMatchObject({ code: 'InvalidTarget' });
        await value.discardSend(item.localId);
        await expect(messages.outbox(account)).resolves.toEqual([]);
        await expect(value.queueSend('chat/x', ' ')).rejects.toMatchObject({ code: 'InvalidTarget' });
    });
    it('rejects bad sync options', async () => {
        const value = session();
        await value.connect();
        expect(() => value.attachStore(store(), { historyPages: 0 })).toThrow(NativeTeamsError);
    });
});
