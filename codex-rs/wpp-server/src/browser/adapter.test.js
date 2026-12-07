// Controlled contract tests for the production adapter, not a WhatsApp integration test.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

function wid(value) {
    return { _serialized: value, isLid: () => value.endsWith('@lid') };
}

async function main() {
    const number = '5511999999999';
    const phone = wid(`${number}@c.us`);
    const lid = wid('12345@lid');
    const other = wid('67890@lid');
    const self = wid('22222@lid');
    const chat = { id: lid };
    const socket = { hasSynced: false, state: 'OPENING' };
    let add;
    let saved;
    let sendError;
    class MsgKey {
        constructor(value) {
            Object.assign(this, value);
            this._serialized = `true_${value.to._serialized}_${value.id}`;
        }
        static async newId() { return 'PROVIDER_GENERATED'; }
    }
    const modules = {
        WAWebSocketModel: { Socket: socket },
        WAWebWidFactory: { createWid: value => { assert.equal(value, phone._serialized); return phone; } },
        WAWebQueryExistsJob: { queryWidExists: async value => { assert.equal(value, phone); return { wid: phone }; } },
        WAWebApiContact: { getCurrentLid: value => { assert.equal(value, phone); return lid; } },
        WAWebCollections: {
            Chat: { get: value => { assert.equal(value, lid); return chat; } },
            Msg: { on: (event, listener) => { assert.equal(event, 'add'); add = listener; }, get: id => saved?.id._serialized === id ? saved : undefined },
        },
        WAWebQuotedMsgModelUtils: { getQuotedMsgObj: msg => msg.quote },
        WAWebUserPrefsMeUser: { getMaybeMeLidUser: () => self },
        WAWebMsgKey: MsgKey,
        WAWebGetEphemeralFieldsMsgActionsUtils: { getEphemeralFields: value => { assert.equal(value, chat); return {}; } },
        WAWebSendMsgChatAction: {
            addAndSendMsgToChat: (selected, message) => {
                assert.equal(selected, chat);
                assert.equal(message.body, 'outgoing');
                assert.equal(message.from, self);
                saved = { id: message.id };
                return [Promise.resolve(), sendError ? Promise.reject(sendError) : Promise.resolve()];
            },
        },
    };
    const source = fs.readFileSync(path.join(__dirname, 'adapter.js'), 'utf8');
    const context = vm.createContext({ window: { require: name => {
        if (!(name in modules)) throw new Error(`unexpected module ${name}`);
        return modules[name];
    } }, setTimeout, Date, Promise });
    const adapter = vm.runInContext(source, context)(number);
    for (const status of ['OPENING', 'UNLAUNCHED', 'PAIRING', 'CONNECTED']) {
        socket.state = status;
        const poll = adapter.poll();
        assert.equal(poll.state, 'pairing');
        assert.equal(poll.synced, false);
        assert.equal(poll.unpaired, false);
    }
    socket.state = 'UNPAIRED';
    delete socket.hasSynced;
    assert.equal(adapter.poll().unpaired, true);
    socket.state = 'UNPAIRED_IDLE';
    assert.equal(adapter.poll().unpaired, true);
    assert.equal((await adapter.send('outgoing')).error.name, 'NotReady');
    socket.hasSynced = true;
    const syncing = adapter.poll();
    assert.equal(syncing.synced, true);
    assert.equal(syncing.unpaired, false);
    assert.equal(syncing.state, 'pairing');
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(adapter.poll().state, 'ready');
    socket.hasSynced = false;
    assert.equal(adapter.poll().state, 'pairing');
    assert.equal((await adapter.send('outgoing')).error.name, 'NotReady');
    socket.hasSynced = true;
    assert.equal(adapter.poll().state, 'ready');

    const sentId = `true_${lid._serialized}_PROVIDER_GENERATED`;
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
    add(message(lid, { id: { _serialized: 'self', fromMe: true, remote: lid } }));
    add(message(wid('group@g.us')));
    add(message(lid, { broadcast: true }));
    add(message(lid, { type: 'image' }));
    add(message(lid, { mediaObject: {} }));
    add(message(lid, { caption: 'media caption' }));
    add(message(lid, { type: 'notification' }));
    add(message(lid, { isNewMsg: false }));
    add(message(lid, { quote: undefined }));
    add(message(lid, { quote: { id: { _serialized: 'incoming', fromMe: false, remote: lid } } }));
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

    sendError = Object.assign(new Error('private outgoing content'), { name: 'ProviderSendError', code: 503 });
    const rejected = await adapter.send('outgoing');
    assert.equal(rejected.error.name, 'ProviderSendError');
    assert.equal(rejected.error.code, 503);
    assert.equal(JSON.stringify(rejected).includes('private outgoing content'), false);

    const incompatible = message(lid, { serialize() { throw new TypeError('private quote content'); } });
    add(incompatible);
    const status = adapter.poll();
    assert.equal(status.state, 'error');
    assert.equal(status.error.stage, 'quote');
    assert.equal(status.error.name, 'TypeError');
    assert.equal(JSON.stringify(status).includes('private quote content'), false);
}

main().catch(error => { console.error(error); process.exitCode = 1; });
