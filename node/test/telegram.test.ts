import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { MessagingSession, MessageStore, startMockTelegramServer, TelegramSignIn } from '../src';
import type { MessagingSessionEvent, MockTelegramServer, TelegramSessionOptions } from '../src';

const device = { name: 'Test', appVersion: '1' };
const cleanup: (() => void)[] = [];
afterEach(() => { cleanup.splice(0).reverse().forEach(f => f()); });

async function setup(): Promise<{ telegram: MockTelegramServer; store: MessageStore }> {
    const telegram = await startMockTelegramServer();
    cleanup.push(() => telegram.close());
    const directory = mkdtempSync(join(tmpdir(), 'messaging-telegram-'));
    cleanup.push(() => rmSync(directory, { recursive: true, force: true, maxRetries: 10 }));
    const store = new MessageStore({ directory });
    cleanup.push(() => store.close());
    telegram.addUser(7, 'Sam Lee');
    telegram.addGroup('g8', 'Plans', [7]);
    return { telegram, store };
}

async function connect(telegram: MockTelegramServer, store: MessageStore, options: Partial<TelegramSessionOptions> = {}) {
    const events: MessagingSessionEvent[] = [];
    const session = await MessagingSession.connectTelegram(store, { session: telegram.session, device, ...options }, event => events.push(event));
    cleanup.push(() => session.close());
    await vi.waitFor(() => expect(events.some(e => e.kind === 'refreshed')).toBe(true), 15_000);
    return { session, events };
}

describe('a personal Telegram account on the mock server', () => {
    it('signs in with a code and a password, and signs out', async () => {
        const { telegram, store } = await setup();
        telegram.revoke();
        telegram.setPassword('correct horse');
        const options = { apiId: telegram.apiId, apiHash: telegram.apiHash, phone: telegram.phone, device, mockAddress: telegram.address };
        await expect(TelegramSignIn.start({ ...options, phone: '+1' })).rejects.toMatchObject({ name: 'MessagingError', code: 'Invalid' });
        await expect(TelegramSignIn.start({ ...options, apiHash: 'x' })).rejects.toMatchObject({ code: 'Configuration' });
        const signIn = await TelegramSignIn.start(options);
        expect(signIn.codeSent).toBe('app');
        await expect(signIn.code('1')).rejects.toMatchObject({ code: 'Invalid' });
        expect(await signIn.code(telegram.code)).toEqual({ passwordHint: 'the usual' });
        await expect(signIn.password('wrong')).rejects.toMatchObject({ code: 'Invalid' });
        const { session: secret } = await signIn.password('correct horse');
        signIn.close();
        await expect(signIn.code('1')).rejects.toMatchObject({ code: 'Closed' });

        const { session } = await connect(telegram, store, { session: secret });
        expect(session.account).toMatchObject({ provider: 'telegram', userId: '1000', displayName: 'Mock Me' });
        await session.signOut();
        expect(telegram.signedIn).toBe(false);
        session.close();
        await expect(connect(telegram, store, { session: secret })).rejects.toMatchObject({ code: 'Authentication' });
        await expect(connect(telegram, store, { session: 'x' })).rejects.toMatchObject({ code: 'Configuration' });
    });

    it('reads, writes and hears chats', async () => {
        const { telegram, store } = await setup();
        telegram.postAs(7, 'u7', 'hello');
        const { session, events } = await connect(telegram, store);
        expect(await session.chats()).toMatchObject([{ id: 'u7', kind: 'direct', title: 'Sam Lee', unread: true, lastMessage: { text: 'hello' } }]);
        const [message] = (await session.messages('u7')).messages;
        const id = await session.send('u7', { text: 'hi', replyTo: message.id });
        await session.react('u7', message.id, '👍');
        await session.markRead('u7', message.id);
        await session.setTyping('u7');
        expect(telegram.messages('u7')).toEqual([
            { id: Number(message.id), fromSelf: false, text: 'hello', hasFile: false, reactions: ['👍'] },
            { id: Number(id), fromSelf: true, text: 'hi', replyTo: Number(message.id), hasFile: false, reactions: [] },
        ]);
        expect([telegram.readUpTo('u7'), telegram.typingCount('u7')]).toEqual([Number(message.id), 1]);

        telegram.typeAs(7, 'g8');
        const file = telegram.shareFileAs(7, 'g8', 'notes.txt', 'text/plain', Buffer.from('notes'));
        await vi.waitFor(() => expect(events).toContainEqual(expect.objectContaining({ kind: 'messageAdded', message: expect.objectContaining({ conversationId: 'g8' }) })), 10_000);
        expect(events).toContainEqual({ kind: 'typing', conversationId: 'g8', userId: '7' });
        const [shared] = (await session.messages('g8')).messages;
        expect(shared).toMatchObject({ id: String(file), attachments: [{ kind: 'file', name: 'notes.txt' }] });
        expect((await session.download('g8', shared.id, shared.attachments[0].id!, 100)).toString()).toBe('notes');

        telegram.refuseNext('messages.sendMessage', 403, 'CHAT_WRITE_FORBIDDEN');
        await expect(session.send('g8', { text: 'x' })).rejects.toMatchObject({ code: 'Permission', delivery: 'Rejected' });
        expect(() => telegram.postAs(7, 'g9', 'x')).toThrow();
    });

    it('keeps the mutes of the app and of Telegram', async () => {
        const { telegram, store } = await setup();
        telegram.addUser(9, 'Ana');
        for (const id of [7, 9]) {
            telegram.postAs(id, `u${id}`, 'hello');
            telegram.arrange(`u${id}`, false, false, true);
        }
        const { session } = await connect(telegram, store, { unmuted: ['u7'] });
        const muted = async () => Object.fromEntries((await session.chats()).map(c => [c.id, c.muted]));
        expect(await muted()).toEqual({ u7: false, u9: true });
        session.setMuted('u9', false);
        expect(await muted()).toEqual({ u7: false, u9: false });
    });
});
