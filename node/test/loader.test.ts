import { afterEach, describe, expect, it } from 'vitest';
import { configureNativeAddon, loadNativeAddon, NativeAddonLoadError, resetNativeAddonCache } from '../src/loader';
import { loadNativeMessaging } from '../src/messaging';

describe('native addon loader', () => {
    const savedPath = process.env.MESSAGING_NODE_PATH;
    afterEach(() => {
        if (savedPath === undefined) delete process.env.MESSAGING_NODE_PATH;
        else process.env.MESSAGING_NODE_PATH = savedPath;
        configureNativeAddon(() => { throw new NativeAddonLoadError('reset'); });
        resetNativeAddonCache();
    });

    it('uses a module a host addon configured', () => {
        const host = { marker: 1 };
        configureNativeAddon(host);
        expect(loadNativeAddon()).toBe(host);
    });

    it('loads the host module lazily and once', () => {
        let calls = 0;
        configureNativeAddon(() => { calls += 1; return { marker: calls }; });
        expect(calls).toBe(0);
        loadNativeAddon();
        loadNativeAddon();
        expect(calls).toBe(1);
    });

    it('reports a host without the auth exports as a missing capability', () => {
        configureNativeAddon({});
        expect(() => loadNativeMessaging()).toThrow(/messaging-sdk: missing messaging connector capability/);
    });

    it('wraps a failing host loader in NativeAddonLoadError', () => {
        configureNativeAddon(() => { throw new Error('boom'); });
        expect(() => loadNativeAddon()).toThrow(NativeAddonLoadError);
        expect(() => loadNativeAddon()).toThrow(/boom/);
    });
});
