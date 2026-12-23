import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { MessagingSession, MessageStore, startMockSlackServer } from '../src';
import type { MessagingSessionEvent, MockSlackServer } from '../src';

const cleanup: (() => void)[] = [];
afterEach(() => { cleanup.splice(0).reverse().forEach(f => f()); });

async function workspace(): Promise<{ slack: MockSlackServer; store: MessageStore }> {
    const slack = await startMockSlackServer();
    cleanup.push(() => slack.close());
    const directory = mkdtempSync(join(tmpdir(), 'messaging-session-'));
    cleanup.push(() => rmSync(directory, { recursive: true, force: true, maxRetries: 10 }));
    const store = new MessageStore({ directory });
    cleanup.push(() => store.close());
    slack.addUser('U0ANA', 'Ana');
    slack.addDirectMessage('D0ANA', 'U0ANA');
    slack.addChannel('C0LAUNCH', 'launch', ['U0ANA']);
    return { slack, store };
}

async function connect(slack: MockSlackServer, store: MessageStore) {
    const events: MessagingSessionEvent[] = [];
    const session = await MessagingSession.connectSlack(store,
        { token: slack.token, appToken: slack.appToken, baseUrl: slack.baseUrl }, event => events.push(event));
    cleanup.push(() => session.close());
    await vi.waitFor(() => expect(events.some(e => e.kind === 'refreshed')).toBe(true), 15_000);
    return { session, events };
}

describe('messaging session on the mock Slack', () => {
    it('lists chats and channels and reports the account', async () => {
        const { slack, store } = await workspace();
        slack.postAs('U0ANA', 'D0ANA', 'hello');
        const { session } = await connect(slack, store);
        expect(session.account).toEqual({ provider: 'slack', userId: 'U0ME', displayName: 'coc', workspaceId: 'T0MOCK', workspaceName: 'Mock workspace' });
        expect(session.state).toEqual({ signedOut: false, live: true });
        expect(await session.chats()).toMatchObject([{ id: 'D0ANA', kind: 'direct', title: 'Ana', unread: true, lastMessage: { text: 'hello', authorName: 'Ana' } }]);
        expect(await session.channels()).toMatchObject([{ id: 'C0LAUNCH', kind: 'channel', title: 'launch' }]);
        expect(await session.search('HELLO')).toMatchObject([{ conversationId: 'D0ANA' }]);
    });

    it('sends, replies, edits, deletes, reacts and marks read', async () => {
        const { slack, store } = await workspace();
        const { session } = await connect(slack, store);
        const id = await session.send('C0LAUNCH', { text: '@Ana look', mentions: [{ userId: 'U0ANA', displayName: 'Ana' }] });
        await session.send('C0LAUNCH', { text: 'more', replyTo: id });
        await session.react('C0LAUNCH', id, '👍');
        const page = await session.messages('C0LAUNCH');
        expect(page).toMatchObject({ messages: [{ id, text: '@Ana look', replyCount: 1, reactions: [{ key: '👍', userIds: ['U0ME'] }] }] });
        expect((await session.thread('C0LAUNCH', id)).map(m => m.text)).toEqual(['@Ana look', 'more']);
        await session.edit('C0LAUNCH', id, { text: 'changed' });
        expect(slack.messages('C0LAUNCH')[0].text).toBe('changed');
        await session.markRead('C0LAUNCH', id);
        expect(slack.readUpTo('C0LAUNCH')).toBe(id);
        await session.delete('C0LAUNCH', id);
        expect(slack.messages('C0LAUNCH').map(m => m.text)).toEqual(['more']);
    });

    it('sends and downloads files', async () => {
        const { slack, store } = await workspace();
        const { session } = await connect(slack, store);
        const data = Buffer.from([0x89, 0x50, 0x4e, 0x47]);
        const id = await session.send('D0ANA', { text: '', files: [{ data, filename: 'a.png', mimeType: 'image/png' }] });
        const [message] = (await session.messages('D0ANA')).messages;
        expect(message).toMatchObject({ id, attachments: [{ kind: 'image', name: 'a.png' }] });
        expect(await session.download('D0ANA', id, message.attachments[0].id!, 1024)).toEqual(data);
        await expect(session.download('D0ANA', id, message.attachments[0].id!, 2)).rejects.toMatchObject({ code: 'SizeLimit' });
    });

    it('streams live messages with notifications and honours mute and policy', async () => {
        const { slack, store } = await workspace();
        const { session, events } = await connect(slack, store);
        const id = slack.postAs('U0ANA', 'D0ANA', 'ping');
        await vi.waitFor(() => expect(events).toContainEqual(expect.objectContaining({
            kind: 'notify', totalUnread: 1, notification: expect.objectContaining({ conversationId: 'D0ANA', messageId: id, sender: 'Ana', preview: 'ping', reason: 'direct' }),
        })), 10_000);
        expect(events).toContainEqual(expect.objectContaining({ kind: 'messageAdded', message: expect.objectContaining({ id, text: 'ping' }) }));
        expect([session.kind('D0ANA'), session.kind('C0LAUNCH'), session.kind('C0NONE')]).toEqual(['direct', 'channel', undefined]);
        session.viewed('D0ANA');
        await vi.waitFor(() => expect(events).toContainEqual({ kind: 'clear', conversationId: 'D0ANA', totalUnread: 0 }));

        session.setMuted('D0ANA', true);
        session.setNotifyPolicy({ channels: 'all' });
        events.length = 0;
        slack.postAs('U0ANA', 'D0ANA', 'quiet');
        slack.postAs('U0ANA', 'C0LAUNCH', 'loud');
        await vi.waitFor(() => expect(events.filter(e => e.kind === 'notify')).toMatchObject([{ notification: { conversationId: 'C0LAUNCH', title: 'launch' } }]), 10_000);
        expect(() => session.setNotifyPolicy({ groups: 'some' })).toThrow(expect.objectContaining({ code: 'Invalid' }));
    });

    it('refuses a wrong token and says so when one is revoked', async () => {
        const { slack, store } = await workspace();
        await expect(MessagingSession.connectSlack(store, { token: 'xoxp-wrong', baseUrl: slack.baseUrl }, () => undefined))
            .rejects.toMatchObject({ name: 'MessagingError', code: 'Authentication' });
        await expect(MessagingSession.connectSlack(store, { token: slack.token, appToken: 'xapp-wrong', baseUrl: slack.baseUrl }, () => undefined))
            .rejects.toMatchObject({ code: 'Authentication' });
        await expect(MessagingSession.connectSlack(store, { token: 'x', baseUrl: 'http://example.com/api' }, () => undefined))
            .rejects.toMatchObject({ code: 'Configuration' });
        const { session, events } = await connect(slack, store);
        slack.revoke();
        await expect(session.send('D0ANA', { text: 'x' })).rejects.toMatchObject({ code: 'Authentication', delivery: 'Rejected' });
        await vi.waitFor(() => expect(events).toContainEqual({ kind: 'status', state: expect.objectContaining({ signedOut: true }) }));
        expect(session.state.signedOut).toBe(true);
        session.close();
        expect(() => session.state).toThrow(expect.objectContaining({ code: 'Closed' }));
        await expect(session.chats()).rejects.toMatchObject({ code: 'Closed' });
    });
});
