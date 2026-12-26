// Controlled contract tests with synthetic identities, not a WhatsApp integration test.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const number = '5511999999999';
const phoneId = '5511999999999@c.us';
const lidId = '12345@lid';
const sentId = 'true_12345@lid_PROVIDER_GENERATED';
const source = fs.readFileSync(path.join(__dirname, 'adapter.js'), 'utf8');
const qrSource = fs.readFileSync(path.join(__dirname, 'qr.js'), 'utf8');

function wid(value, field = '_serialized') {
    return { [field]: value, isLid: () => value.endsWith('@lid') };
}

function fixture({ phone = wid(phoneId), registered = phone, lid = wid(lidId), selected = lid } = {}) {
    const other = wid('67890@lid');
    const self = wid('22222@lid');
    const chat = { id: selected };
    const socket = { hasSynced: false };
    const bus = { socketState: 'OPENING' };
    let saved;
    const control = {
        minted: { _serialized: sentId },
        stored: { id: { _serialized: sentId } },
        storageKey: sentId,
        lookupIds: [],
        submissions: 0,
        queries: 0,
        expectedText: 'outgoing',
        sendError: null,
        queryGate: null,
        add: null,
        removed: 0,
        refreshed: 0,
        loggedOut: 0,
    };
    socket.logout = () => { control.loggedOut++; };
    class MsgKey {
        constructor(value) {
            Object.assign(this, value, control.minted);
        }
        static async newId() { return 'PROVIDER_GENERATED'; }
    }
    const modules = {
        WAWebSocketModel: { Socket: socket },
        WAWebBackendEventBus: { BackendEventBus: bus },
        WAWebWidFactory: { createWid: value => { assert.equal(value, phoneId); return phone; } },
        WAWebQueryExistsJob: { queryWidExists: async value => { assert.equal(value, phone); control.queries++; if (control.queryGate) await control.queryGate; return { wid: registered }; } },
        WAWebApiContact: { getCurrentLid: value => { assert.equal(value, phone); return lid; } },
        WAWebCollections: {
            Chat: { get: value => { assert.equal(value, lid || registered); return chat; } },
            Msg: {
                on: (event, listener) => { assert.equal(event, 'add'); control.add = listener; },
                off: (event, listener) => { assert.equal(event, 'add'); assert.equal(listener, control.add); control.add = null; control.removed++; },
                get: id => { control.lookupIds.push(id); return id === control.storageKey ? saved : undefined; },
            },
        },
        WAWebQuotedMsgModelUtils: { getQuotedMsgObj: msg => msg.quote },
        WAWebUserPrefsMeUser: { getMaybeMeLidUser: () => self },
        WAWebMsgKey: MsgKey,
        WAWebGetEphemeralFieldsMsgActionsUtils: { getEphemeralFields: value => { assert.equal(value, chat); return {}; } },
        WAWebSendMsgChatAction: {
            addAndSendMsgToChat: (selected, message) => {
                assert.equal(selected, chat);
                assert.equal(message.body, control.expectedText);
                assert.equal(message.from, self);
                control.submissions++;
                saved = control.stored;
                return [Promise.resolve(), control.sendError ? Promise.reject(control.sendError) : Promise.resolve()];
            },
        },
    };
    bus.triggerRefreshQR = async () => { control.refreshed++; };
    const context = vm.createContext({ window: { require: name => {
        if (!(name in modules)) throw new Error(`unexpected module ${name}`);
        return modules[name];
    } }, setTimeout, Date, Promise, Blob, btoa });
    const adapter = vm.runInContext(source, context)(number);
    return { adapter, socket, bus, modules, control, phone, lid, other };
}

async function ready({ adapter, socket }) {
    socket.hasSynced = true;
    assert.equal(adapter.poll().state, 'linked');
    await adapter.prepare();
    return adapter.poll();
}

async function main() {
    const { adapter, socket, bus, modules, control, lid, other } = fixture();
    const add = msg => control.add(msg);
    for (const status of ['OPENING', 'UNLAUNCHED', 'PAIRING', 'CONNECTED']) {
        bus.socketState = status;
        const poll = adapter.poll();
        assert.equal(poll.state, 'checking');
        assert.equal(poll.synced, false);
        assert.equal(poll.unpaired, false);
    }
    delete modules.WAWebSocketModel;
    bus.socketState = 'UNPAIRED';
    assert.equal(adapter.poll().unpaired, true);
    let snapshots = 0;
    const snapshot = () => { snapshots++; return { status: 'pending' }; };
    assert.equal((await adapter.startPairing(snapshot)).state, 'unpaired');
    assert.equal(snapshots, 0);
    bus.socketState = 'UNPAIRED_IDLE';
    assert.equal(adapter.poll().unpaired, true);
    assert.equal(control.refreshed, 0);
    assert.equal((await adapter.startPairing(snapshot)).state, 'unpaired');
    assert.equal(control.refreshed, 1);
    assert.equal((await adapter.startPairing(snapshot)).state, 'unpaired');
    assert.equal(control.refreshed, 2);
    assert.equal(snapshots, 2);
    assert.equal((await adapter.startPairing(() => ({ status: 'interrupted' }))).error.name, 'QrSnapshotUnavailable');
    assert.equal(control.refreshed, 2);
    assert.equal((await adapter.send('outgoing')).error.name, 'NotReady');
    delete modules.WAWebBackendEventBus;
    assert.equal(adapter.poll().state, 'checking');
    assert.equal((await adapter.startPairing(snapshot)).state, 'checking');
    modules.WAWebSocketModel = { Socket: socket };
    socket.hasSynced = true;
    const syncing = adapter.poll();
    assert.equal(syncing.synced, true);
    assert.equal(syncing.unpaired, false);
    assert.equal(syncing.state, 'linked');
    modules.WAWebBackendEventBus = { BackendEventBus: bus };
    assert.equal(control.queries, 0);
    assert.equal((await adapter.prepare()).ready, true);
    assert.equal(adapter.poll().state, 'linked');
    socket.hasSynced = false;
    bus.socketState = 'OPENING';
    assert.equal(adapter.poll().state, 'checking');
    assert.equal((await adapter.send('outgoing')).error.name, 'NotReady');
    socket.hasSynced = true;
    assert.equal(adapter.poll().state, 'linked');
    assert.equal((await adapter.prepare()).ready, true);

    assert.equal((await adapter.send('outgoing')).id, sentId);
    assert.notEqual(sentId, 'PROVIDER_GENERATED');

    const quoted = { id: { _serialized: sentId, fromMe: true, remote: lid } };
    const message = (remote, overrides = {}) => ({
        isNewMsg: true, id: { _serialized: 'false_12345@lid_FRESH', fromMe: false, remote },
        type: 'chat', body: 'answer', quote: quoted, serialize() { return { quotedMsg: this.quote }; }, ...overrides,
    });
    const unauthorized = message(other);
    Object.defineProperty(unauthorized, 'body', { get() { throw new Error('read unauthorized text'); } });
    add(unauthorized);
    const unknownRemote = message({});
    Object.defineProperty(unknownRemote, 'body', { get() { throw new Error('read unknown text'); } });
    add(unknownRemote);
    add(message(other, { type: 'ciphertext', once() { throw new Error('observed unauthorized ciphertext'); } }));
    add(message(lid, { id: { _serialized: 'self', fromMe: true, remote: lid } }));
    add(message(wid('group@g.us')));
    add(message(lid, { broadcast: true }));
    add(message(lid, { isStatusV3: true }));
    add(message(lid, { type: 'image' }));
    add(message(lid, { mediaObject: {} }));
    add(message(lid, { caption: 'media caption' }));
    add(message(lid, { type: 'notification' }));
    add(message(lid, { isNewMsg: false }));
    add(message(lid, { quote: undefined }));
    add(message(lid, { quote: { id: { _serialized: 'incoming', fromMe: false, remote: lid } } }));
    add(message(lid, { quote: { id: { _serialized: sentId, fromMe: true, remote: other } } }));
    add(message(lid, { quote: { id: { _serialized: sentId, fromMe: true, remote: {} } } }));
    add(message(lid, { quote: { id: { fromMe: true, remote: lid } } }));
    add(message(lid, { id: { fromMe: false, remote: lid } }));
    assert.equal(adapter.poll().messages.length, 0);

    add(message(lid));
    const received = adapter.poll().messages;
    assert.equal(received.length, 1);
    assert.equal(received[0].id, 'false_12345@lid_FRESH');
    assert.equal(received[0].quoted_id, sentId);
    assert.equal(received[0].text, 'answer');
    assert.equal(adapter.poll().messages.length, 0);

    let decrypted;
    const encrypted = message(lid, { type: 'ciphertext', once: (event, listener) => { assert.equal(event, 'change:type'); decrypted = listener; } });
    add(encrypted);
    encrypted.type = 'chat';
    decrypted(encrypted);
    assert.equal(adapter.poll().messages[0].quoted_id, sentId);

    control.sendError = Object.assign(new Error('private outgoing content'), { name: 'ProviderSendError', code: 503 });
    const submissions = control.submissions;
    const rejected = await adapter.send('outgoing');
    assert.equal(rejected.error.name, 'ProviderSendError');
    assert.equal(rejected.error.code, 503);
    assert.equal(JSON.stringify(rejected).includes('private outgoing content'), false);
    assert.equal(control.submissions, submissions + 1);

    const incompatible = message(lid, { serialize() { throw new TypeError('private quote content'); } });
    add(incompatible);
    const status = adapter.poll();
    assert.equal(status.state, 'linked');
    assert.equal(status.target_error.stage, 'quote');
    assert.equal(status.target_error.name, 'TypeError');
    assert.equal(JSON.stringify(status).includes('private quote content'), false);

    await representationCases();
    await mediaCases();
    await unavailableSentIdCases();
    await targetIdentityCases();
    await relinkCases();
    await qrRefreshCases();
}

async function mediaCases() {
    const { adapter, socket, control, modules, lid, other } = fixture();
    await ready({ adapter, socket });
    const id = 'false_12345@lid_MEDIA';
    const quote = { id: { _serialized: sentId, remote: lid, fromMe: true } };
    let current;
    let downloads = 0;
    let cached;
    modules.WAWebCollections.Msg.get = key => key === id ? current : undefined;
    modules.WAWebMediaInMemoryBlobCache = { InMemoryMediaBlobCache: {
        get: hash => hash === 'hash' ? cached : undefined,
    } };
    function receive(overrides = {}) {
        current = {
            id: { _serialized: id, remote: lid, fromMe: false },
            isNewMsg: true, type: 'image', body: 'thumbnail', size: 3, quote,
            serialize() { return { quotedMsg: this.quote }; },
            mediaData: { mediaStage: 'RESOLVED' },
            mediaObject: { filehash: 'hash', mediaBlob: { forceToBlob: () => new Blob(['abc']) } },
            async downloadMedia() { downloads++; },
            ...overrides,
        };
        control.add(current);
        return adapter.poll().messages;
    }
    const request = { id, quoted_id: sentId, kind: 'image', text: '' };
    for (const forbidden of [
        { isViewOnce: true }, { broadcast: true }, { isStatusV3: true }, { type: 'video' },
        { isNewMsg: false }, { id: { _serialized: id, remote: other, fromMe: false } },
        { quote: { id: { ...quote.id, remote: other } } },
    ]) {
        assert.equal(receive(forbidden).length, 0);
        assert.equal(await adapter.download(request, 3), null);
    }
    const [photo] = receive();
    assert.deepEqual({ ...photo }, { id, quoted_id: sentId, attachment_kind: 'image', text: '' });
    assert.equal(downloads, 0);
    assert.equal((await adapter.download(request, 3)).data_base64, 'YWJj');
    assert.equal(await adapter.download(request, 3), null);
    assert.equal(downloads, 1);

    cached = new Blob(['xyz']);
    const [document] = receive({ type: 'document', filename: 'file.pdf', caption: '1' });
    assert.equal(document.text, '1');
    assert.equal(document.attachment_kind, 'document');
    const result = await adapter.download({ ...request, kind: 'document', text: '1' }, 3);
    assert.deepEqual({ ...result }, { kind: 'document', filename: 'file.pdf', data_base64: 'eHl6' });
    assert.equal(downloads, 2);

    for (const wrong of [{ quoted_id: 'wrong' }, { kind: 'document' }, { text: 'different' }]) {
        receive();
        assert.equal(await adapter.download({ ...request, ...wrong }, 3), null);
    }
    receive({ size: 4 });
    assert.equal(await adapter.download(request, 3), null);
    receive();
    current = { ...current };
    assert.equal(await adapter.download(request, 3), null);
    assert.equal(downloads, 2);
    cached = new Blob(['oversized']);
    assert.equal(receive({ caption: 'not text alone' }).length, 1);
    assert.equal(await adapter.download({ ...request, text: 'not text alone' }, 3), null);
    assert.equal(adapter.poll().messages.length, 0);
    cached = null;
    for (const change of [
        () => { current = { ...current }; },
        () => { current.type = 'document'; },
        () => { current.quote = null; },
        () => { current.mediaData.mediaStage = 'ERROR_EXPIRED'; },
        () => { throw new Error('private filename'); },
        () => { socket.hasSynced = false; },
        () => { adapter.logout(); socket.hasSynced = true; },
    ]) {
        socket.hasSynced = true;
        receive({ async downloadMedia() { await Promise.resolve(); change(); } });
        assert.equal(await adapter.download(request, 3), null);
    }
}

async function qrRefreshCases() {
    class Canvas {
        constructor() { this.width = 16; this.height = 16; this.pixels = 'blank'; }
        toDataURL() { return `data:image/png;base64,${this.pixels}`; }
    }
    class Observer {
        constructor(callback) { this.callback = callback; this.records = []; }
        observe() {}
        disconnect() {}
        takeRecords() { return this.records.splice(0); }
    }
    const canvas = new Canvas();
    canvas.pixels = 'stale';
    const holder = { querySelector: name => name === 'canvas' ? canvas : null };
    let currentHolder = holder;
    const document = {
        querySelector: name => name === '[data-ref]' ? currentHolder : null,
        createElement: name => { assert.equal(name, 'canvas'); return new Canvas(); },
    };
    let refreshes = 0;
    const bus = { socketState: 'UNPAIRED_IDLE', triggerRefreshQR() { refreshes++; this.socketState = 'UNPAIRED'; } };
    const modules = { WAWebBackendEventBus: { BackendEventBus: bus } };
    const window = { require: name => {
        if (!(name in modules)) throw new Error('module unavailable');
        return modules[name];
    } };
    window.top = window;
    const context = vm.createContext({ window, document, location: { origin: 'https://fixture.invalid' }, HTMLCanvasElement: Canvas, MutationObserver: Observer });
    const adapter = vm.runInContext(source, context)(number);
    const read = vm.runInContext(qrSource, context);
    window.__cooldexWhatsApp = adapter;
    const qr = beforeRefresh => read('https://fixture.invalid', beforeRefresh);

    assert.equal(adapter.poll().state, 'unpaired');
    assert.equal(refreshes, 0);
    // No viewer has read the old canvas when the explicit action takes its snapshot.
    assert.equal((await adapter.startPairing(() => qr(true))).state, 'unpaired');
    assert.equal(refreshes, 1);
    assert.equal(qr().status, 'pending');
    canvas.pixels = 'fresh-one';
    assert.equal(qr().data, 'data:image/png;base64,fresh-one');

    bus.socketState = 'UNPAIRED_IDLE';
    assert.equal(qr().status, 'pending');
    assert.equal(adapter.poll().state, 'unpaired');
    assert.equal(refreshes, 1);
    assert.equal((await adapter.startPairing(() => qr(true))).state, 'unpaired');
    assert.equal(refreshes, 2);
    assert.equal(qr().status, 'pending');
    canvas.pixels = 'fresh-two';
    assert.equal(qr().data, 'data:image/png;base64,fresh-two');

    bus.socketState = 'UNPAIRED_IDLE';
    currentHolder = null;
    assert.equal((await adapter.startPairing(() => qr(true))).state, 'unpaired');
    currentHolder = holder;
    assert.equal(qr().status, 'pending');
    canvas.pixels = 'fresh-three';
    assert.equal(qr().data, 'data:image/png;base64,fresh-three');

    window.__cooldexPairingQr.observer.disconnect();
    delete window.__cooldexPairingQr;
    bus.socketState = 'UNPAIRED_IDLE';
    currentHolder = null;
    assert.equal((await adapter.startPairing(() => qr(true))).state, 'unpaired');
    currentHolder = holder;
    canvas.pixels = 'first-fresh';
    assert.equal(qr().data, 'data:image/png;base64,first-fresh');

    // The socket can leave the QR screen between the two link checks.
    canvas.toDataURL = () => {
        bus.socketState = 'OPENING';
        return 'data:image/png;base64,not-for-display';
    };
    assert.deepEqual({ ...qr() }, { status: 'pending' });
    assert.equal(adapter.poll().state, 'checking');
    assert.deepEqual({ ...qr() }, { status: 'pending' });
    assert.equal(qr(true).status, 'unavailable');
    delete modules.WAWebBackendEventBus;
    assert.equal(adapter.poll().state, 'checking');
    assert.deepEqual({ ...qr() }, { status: 'pending' });
    modules.WAWebSocketModel = { Socket: { hasSynced: true } };
    assert.equal(adapter.poll().state, 'linked');
    assert.equal(qr().status, 'synced');
    assert.equal(read('https://other.invalid').status, 'unavailable');
}

async function representationCases() {
    for (const mintedField of ['_serialized', '$1']) {
        for (const storedField of ['_serialized', '$1']) {
            const phone = wid(phoneId, '$1');
            const registered = wid(phoneId, '$1');
            const lid = wid(lidId, '$1');
            const { adapter, socket, control } = fixture({ phone, registered, lid });
            assert.equal((await ready({ adapter, socket })).state, 'linked');
            control.minted = { [mintedField]: sentId };
            control.stored = { id: { [storedField]: sentId } };
            control.expectedText = 'Question 1: Continue?\n1. Yes\n2. No';

            const sent = await adapter.send(control.expectedText);
            assert.equal(sent.id, sentId);
            assert.deepEqual(control.lookupIds, [sentId]);
            assert.equal(control.submissions, 1);

            const quote = { id: { $1: sentId, fromMe: true, remote: wid(lidId, '$1') } };
            const incoming = {
                isNewMsg: true,
                id: { $1: 'false_12345@lid_FRESH', fromMe: false, remote: wid(lidId, '$1') },
                type: 'chat', body: '1', quote,
                serialize() { return { quotedMsg: this.quote }; },
            };
            control.add(incoming);
            const received = adapter.poll().messages;
            assert.equal(received.length, 1);
            assert.equal(received[0].id, 'false_12345@lid_FRESH');
            assert.equal(received[0].quoted_id, sent.id);
            assert.equal(received[0].text, '1');

            incoming.id.$1 = 'false_12345@lid_OTHER';
            incoming.quote = { id: { $1: 'true_12345@lid_WRONG', fromMe: true, remote: lid } };
            control.add(incoming);
            const wrongQuote = adapter.poll().messages;
            assert.equal(wrongQuote.length, 1);
            assert.equal(wrongQuote[0].quoted_id, 'true_12345@lid_WRONG');
            assert.notEqual(wrongQuote[0].quoted_id, sent.id);
        }
    }
}

async function unavailableSentIdCases() {
    const { adapter, socket, control } = fixture();
    assert.equal((await ready({ adapter, socket })).state, 'linked');
    const invalid = [null, {}, { _serialized: '' }, { $1: '' }, { _serialized: 17 }, { $1: 17 }];
    for (const id of invalid) {
        control.minted = id;
        control.stored = { id: { _serialized: sentId } };
        control.lookupIds.length = 0;
        let submissions = control.submissions;
        assert.equal((await adapter.send('outgoing')).error.name, 'SentMessageUnavailable');
        assert.equal(control.submissions, submissions + 1);
        assert.equal(control.lookupIds.length, 0);

        control.minted = { $1: sentId };
        control.stored = { id };
        control.lookupIds.length = 0;
        submissions = control.submissions;
        assert.equal((await adapter.send('outgoing')).error.name, 'SentMessageUnavailable');
        assert.equal(control.submissions, submissions + 1);
        assert.deepEqual(control.lookupIds, [sentId]);
    }

    control.minted = { $1: 'true_12345@lid_UNKNOWN' };
    control.stored = { id: { $1: sentId } };
    control.lookupIds.length = 0;
    let submissions = control.submissions;
    assert.equal((await adapter.send('outgoing')).error.name, 'SentMessageUnavailable');
    assert.equal(control.submissions, submissions + 1);
    assert.deepEqual(control.lookupIds, ['true_12345@lid_UNKNOWN']);

    control.minted = { $1: sentId };
    control.stored = null;
    control.lookupIds.length = 0;
    submissions = control.submissions;
    assert.equal((await adapter.send('outgoing')).error.name, 'SentMessageUnavailable');
    assert.equal(control.submissions, submissions + 1);
    assert.deepEqual(control.lookupIds, [sentId]);

    // The fixture separates lookup and returned ID to detect substituting the minted key.
    control.stored = { id: { $1: 'true_12345@lid_STORED' } };
    control.lookupIds.length = 0;
    submissions = control.submissions;
    assert.equal((await adapter.send('outgoing')).id, 'true_12345@lid_STORED');
    assert.equal(control.submissions, submissions + 1);
    assert.deepEqual(control.lookupIds, [sentId]);
}

async function targetIdentityCases() {
    const cases = [
        [{ phone: null }, 'InvalidTargetIdentity', 0],
        [{ phone: {} }, 'InvalidTargetIdentity', 0],
        [{ phone: { $1: '' } }, 'InvalidTargetIdentity', 0],
        [{ phone: { $1: 17 } }, 'InvalidTargetIdentity', 0],
        [{ phone: { $1: '12345@g.us' } }, 'InvalidTargetIdentity', 0],
        [{ registered: null }, 'TargetNotRegistered', 1],
        [{ registered: {} }, 'TargetNotRegistered', 1],
        [{ registered: { $1: '' } }, 'TargetNotRegistered', 1],
        [{ registered: { $1: 17 } }, 'TargetNotRegistered', 1],
        [{ registered: { $1: '12345@g.us' } }, 'TargetNotRegistered', 1],
        [{ lid: {} }, 'InvalidTargetIdentity', 1],
        [{ lid: { $1: '' } }, 'InvalidTargetIdentity', 1],
        [{ lid: { $1: 17 } }, 'InvalidTargetIdentity', 1],
        [{ lid: { $1: '12345@g.us' } }, 'InvalidTargetIdentity', 1],
        [{ selected: wid('67890@lid', '$1') }, 'TargetChatUnavailable', 1],
    ];
    for (const [options, name, queries] of cases) {
        const { adapter, socket, control } = fixture(options);
        socket.hasSynced = true;
        assert.equal(adapter.poll().state, 'linked');
        const status = await adapter.prepare();
        assert.equal(status.error.stage, 'initialize');
        assert.equal(status.error.name, name);
        assert.equal(adapter.poll().state, 'linked');
        assert.equal(control.queries, queries);
        assert.equal(control.add, null);
    }

    const phone = wid(phoneId, '$1');
    const { adapter, socket } = fixture({ phone, lid: null, selected: phone });
    assert.equal((await ready({ adapter, socket })).state, 'linked');
}

async function relinkCases() {
    const { adapter, socket, bus, control, lid } = fixture();
    await ready({ adapter, socket });
    const oldListener = control.add;
    let oldDecryption;
    const quote = { id: { _serialized: sentId, fromMe: true, remote: lid } };
    const message = {
        isNewMsg: true, id: { _serialized: 'incoming', fromMe: false, remote: lid },
        type: 'chat', body: 'old', quote,
        serialize() { return { quotedMsg: this.quote }; },
    };
    oldListener(message);
    oldListener({ ...message, type: 'ciphertext', once: (_, listener) => { oldDecryption = listener; } });
    socket.hasSynced = false;
    bus.socketState = 'UNPAIRED';
    assert.equal(adapter.poll().state, 'unpaired');
    assert.equal(control.removed, 1);
    socket.hasSynced = true;
    assert.equal(adapter.poll().state, 'linked');
    assert.equal(adapter.poll().messages.length, 0);
    assert.equal((await adapter.prepare()).ready, true);
    oldListener(message);
    oldDecryption(message);
    assert.equal(adapter.poll().messages.length, 0);
    control.add(message);
    assert.equal(adapter.poll().messages.length, 1);
    socket.hasSynced = false;
    assert.equal(adapter.logout().error.name, 'NotReady');
    assert.equal(control.loggedOut, 0);
    socket.hasSynced = true;
    assert.equal(adapter.logout().invoked, true);
    assert.equal(control.loggedOut, 1);
    assert.equal(control.removed, 2);
    assert.equal(adapter.poll().messages.length, 0);

    const delayed = fixture();
    let resume;
    delayed.control.queryGate = new Promise(resolve => { resume = resolve; });
    delayed.socket.hasSynced = true;
    const oldPrepare = delayed.adapter.prepare();
    await new Promise(resolve => setImmediate(resolve));
    delayed.socket.hasSynced = false;
    delayed.bus.socketState = 'UNPAIRED';
    assert.equal(delayed.adapter.poll().state, 'unpaired');
    delayed.socket.hasSynced = true;
    assert.equal(delayed.adapter.poll().state, 'linked');
    delayed.control.queryGate = null;
    resume();
    assert.equal((await oldPrepare).error.name, 'NotReady');
    assert.equal(delayed.control.add, null);
    assert.equal((await delayed.adapter.prepare()).ready, true);
}

main().catch(error => { console.error(error); process.exitCode = 1; });
