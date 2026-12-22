import { afterEach, describe, expect, it } from 'vitest';
import { MockTeamsServer, TeamsIc3Session } from '../src/teams';

const tenantId = '11111111-1111-4111-8111-111111111111';
const me = '22222222-2222-4222-8222-222222222222';
const ann = '33333333-3333-4333-8333-333333333333';
const PNG = Buffer.from('\x89PNG\r\n\x1a\nsynthetic', 'latin1');
const sessions: TeamsIc3Session[] = [];
afterEach(() => { sessions.splice(0).forEach(value => value.dispose()); });

async function connected() {
    const server = new MockTeamsServer(me, 'Me Self');
    server.addUser(ann, 'Ann Lee');
    const session = new TeamsIc3Session({
        region: 'amer',
        mockServer: server,
        credentials: { getCredential: async () => ({ token: 'synthetic-token', expiresAtMs: Date.now() + 3600_000, tenantId, userId: me, displayName: 'Me Self' }) },
    });
    sessions.push(session);
    await session.connect();
    return { server, session };
}

describe('IC3 session against the mock Teams server', () => {
    it('lists chats and reads history the mock holds', async () => {
        const { server, session } = await connected();
        const chat = server.createChat('group', 'Plans', [ann]);
        const posted = server.postAs(ann, chat, '<p>lunch?</p>');
        const chats = await session.request({ kind: 'listChats' });
        expect(chats.page.items).toHaveLength(1);
        expect(chats.page.items[0]).toMatchObject({ chatId: chat, title: 'Plans' });
        expect(chats.page.items[0].lastMessage).toMatchObject({ messageId: posted, senderName: 'Ann Lee' });
        const history = await session.request({ kind: 'readMessages', conversationId: chat });
        expect(history.page.items.map(m => m.text.trim())).toEqual(['lunch?']);
    });

    it('sends, edits, reacts, marks read and deletes in the mock', async () => {
        const { server, session } = await connected();
        const chat = server.createChat('oneOnOne', undefined, [ann]);
        const asked = server.postAs(ann, chat, '<p>ready?</p>');
        const sent = await session.request({
            kind: 'sendMessage', conversationId: chat, content: { type: 'text', value: 'yes @Ann Lee' },
            mentions: [{ userId: ann, displayName: 'Ann Lee' }],
            quote: { messageId: asked, authorId: ann, authorName: 'Ann Lee', preview: 'ready?' },
            images: [{ data: PNG, filename: 'chart.png', mimeType: 'image/png' }],
        });
        const stored = server.messages(chat).find(m => m.id === sent.messageId)!;
        expect(stored.fromUserId).toBe(me);
        expect(stored.content).toContain('itemtype="http://schema.skype.com/Reply"');
        expect(JSON.parse(stored.mentionsJson!)[0].mri).toBe(`8:orgid:${ann}`);
        expect(server.image(stored.imageIds[0])).toEqual(PNG);

        const history = await session.request({ kind: 'readMessages', conversationId: chat });
        const mine = history.page.items.find(m => m.messageId === sent.messageId)!;
        expect(mine.quotedMessageId).toBe(asked);
        const image = await session.request({ kind: 'downloadImage', attachmentId: mine.attachments[0].attachmentId! });
        expect(image.data).toEqual(PNG);

        await session.request({ kind: 'editMessage', conversationId: chat, messageId: sent.messageId, content: { type: 'text', value: 'yes!' } });
        await session.request({ kind: 'setReaction', conversationId: chat, messageId: asked, reaction: 'like' });
        await session.request({ kind: 'markRead', conversationId: chat, upToMessageId: asked });
        await session.request({ kind: 'sendTyping', conversationId: chat });
        await session.request({ kind: 'deleteMessage', conversationId: chat, messageId: sent.messageId });
        const after = server.messages(chat);
        expect(after.find(m => m.id === sent.messageId)).toMatchObject({ edited: true, deleted: true });
        expect(server.readPosition(chat)).toMatch(new RegExp(`^${asked};`));
        expect(server.typingCount(chat)).toBe(1);
        const reread = await session.request({ kind: 'readMessages', conversationId: chat });
        expect(reread.page.items.find(m => m.messageId === asked)!.reactions).toEqual([{ key: 'like', userIds: [me] }]);
    });

    it('reports the service errors the mock returns', async () => {
        const { server, session } = await connected();
        const chat = server.createChat('group', undefined, [ann]);
        server.failNext(429, 3);
        await expect(session.request({ kind: 'sendMessage', conversationId: chat, content: { type: 'text', value: 'hi' } }))
            .rejects.toMatchObject({ code: 'RateLimited', retryAfterMs: 3000 });
        expect(server.messages(chat)).toEqual([]);
        await expect(session.request({ kind: 'readMessages', conversationId: '19:elsewhere@thread.v2' }))
            .rejects.toMatchObject({ code: 'NotFound' });
        expect(() => session.watch({}, () => {})).toThrow(expect.objectContaining({ code: 'Unsupported' }));
        server.signOut();
        await expect(session.request({ kind: 'listChats' })).rejects.toMatchObject({ code: 'Authentication' });
        expect(server.requests().at(-1)).toMatchObject({ route: 'ListConversations', status: 401 });
    });
});
