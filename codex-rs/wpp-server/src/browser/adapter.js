// Text-only adaptation of whatsapp-web.js 1.34.7 (Copyright 2019 Pedro S Lopez,
// Apache-2.0; https://github.com/wwebjs/whatsapp-web.js), with full-ID handling
// adapted from its v1.34.8 fix (commit 58ddf1561cd783d6a548fa812eb70a05944604b4).
// The upstream client supports many message types; this adapter retains only direct text.
(function createAdapter(targetNumber) {
    const pending = [];
    const started = Date.now();
    let state = 'loading';
    let failure = null;
    let initializing = false;
    let chat;
    let identities;
    let messages;
    let quotedMessages;

    // Provider exception messages can contain message text or account data.
    function errorInfo(error, stage) {
        const name = typeof error?.name === 'string' && /^[A-Za-z][A-Za-z0-9_]{0,63}$/.test(error.name)
            ? error.name : 'Error';
        const code = Number.isSafeInteger(error?.code) ? error.code : null;
        return { stage, name, code };
    }

    function serialized(value) {
        if (typeof value?._serialized === 'string' && value._serialized) return value._serialized;
        if (typeof value?.$1 === 'string' && value.$1) return value.$1;
        return null;
    }

    function directId(id) {
        return typeof id === 'string' && /^(?:[0-9]+@c\.us|[0-9]+@lid)$/.test(id);
    }

    function acceptMessage(msg) {
        // Check the resolved chat and direction before examining message contents.
        const id = msg?.id;
        const remote = serialized(id?.remote);
        if (id?.fromMe !== false || !identities.has(remote)) return;
        if (msg.type !== 'chat' || msg.isStatusV3 || msg.broadcast || msg.mediaObject || msg.caption) return;
        if (typeof msg.body !== 'string' || !msg.body) return;
        const messageId = serialized(id);
        if (!messageId) return;

        try {
            // The upstream message model marks a quote in its serialized form.
            // Only the already-authorized, fresh text message is inspected here.
            if (!msg.serialize().quotedMsg) return;
            const quoted = quotedMessages.getQuotedMsgObj(msg);
            const quotedId = quoted?.id;
            if (quotedId?.fromMe !== true || !identities.has(serialized(quotedId.remote))) return;
            const fullQuotedId = serialized(quotedId);
            if (!fullQuotedId) return;
            pending.push({ id: messageId, quoted_id: fullQuotedId, text: msg.body });
        } catch (error) {
            failure = errorInfo(error, 'quote');
            state = 'error';
        }
    }

    function onAdd(msg) {
        if (!msg?.isNewMsg) return;
        // Ciphertext can become ordinary text later; never request a resend.
        if (msg.type === 'ciphertext') {
            if (msg.id?.fromMe === false && identities.has(serialized(msg.id?.remote))) {
                msg.once('change:type', acceptMessage);
            }
            return;
        }
        acceptMessage(msg);
    }

    async function initialize() {
        try {
            const widFactory = window.require('WAWebWidFactory');
            const phone = widFactory.createWid(`${targetNumber}@c.us`);
            const phoneId = serialized(phone);
            if (!directId(phoneId)) throw Object.assign(new Error(), { name: 'InvalidTargetIdentity' });
            const result = await window.require('WAWebQueryExistsJob').queryWidExists(phone);
            const registered = result?.wid;
            const registeredId = serialized(registered);
            if (!directId(registeredId)) throw Object.assign(new Error(), { name: 'TargetNotRegistered' });

            const lid = window.require('WAWebApiContact').getCurrentLid(phone);
            const ids = new Set([phoneId, registeredId]);
            if (lid) {
                const lidId = serialized(lid);
                if (!directId(lidId)) throw Object.assign(new Error(), { name: 'InvalidTargetIdentity' });
                ids.add(lidId);
            }
            const target = lid || registered;
            const collections = window.require('WAWebCollections');
            const quoteUtils = window.require('WAWebQuotedMsgModelUtils');
            if (typeof quoteUtils?.getQuotedMsgObj !== 'function') throw Object.assign(new Error(), { name: 'UnsupportedQuoteInterface' });
            const selected = collections.Chat.get(target) ||
                (await window.require('WAWebFindChatAction').findOrCreateLatestChat(target))?.chat;
            if (!selected || !ids.has(serialized(selected.id))) throw Object.assign(new Error(), { name: 'TargetChatUnavailable' });

            chat = selected;
            identities = ids;
            messages = collections.Msg;
            quotedMessages = quoteUtils;
            messages.on('add', onAdd);
            state = 'ready';
            failure = null;
        } catch (error) {
            failure = errorInfo(error, 'initialize');
            state = 'error';
        } finally {
            initializing = false;
        }
    }

    function poll() {
        let synced = false;
        let unpaired = false;
        try {
            const socket = window.require('WAWebSocketModel').Socket;
            synced = socket.hasSynced === true;
            unpaired = !synced && (socket.state === 'UNPAIRED' || socket.state === 'UNPAIRED_IDLE');
            if (!unpaired && typeof socket.hasSynced !== 'boolean') throw Object.assign(new Error(), { name: 'UnsupportedSocketInterface' });
            if (state === 'loading' || state === 'pairing') {
                state = 'pairing';
                failure = null;
                if (synced && !initializing) {
                    initializing = true;
                    void initialize();
                }
            }
        } catch (error) {
            if (state === 'loading' || state === 'pairing') {
                if (Date.now() - started >= 30000) {
                    // Keep probing: the page may simply have been slow to load.
                    failure = errorInfo(error, 'load');
                }
            } else if (state === 'ready') {
                failure = errorInfo(error, 'load');
                state = 'error';
            }
        }
        return { state: state === 'ready' && !synced ? 'pairing' : state, synced, unpaired, error: failure, messages: pending.splice(0) };
    }

    async function send(text) {
        try {
            if (state !== 'ready' || window.require('WAWebSocketModel').Socket.hasSynced !== true) throw Object.assign(new Error(), { name: 'NotReady' });
            const prefs = window.require('WAWebUserPrefsMeUser');
            const from = chat.id.isLid() ? prefs.getMaybeMeLidUser() : prefs.getMaybeMePnUser();
            if (!from) throw Object.assign(new Error(), { name: 'SenderUnavailable' });
            const MsgKey = window.require('WAWebMsgKey');
            const key = new MsgKey({ from, to: chat.id, id: await MsgKey.newId(), selfDir: 'out' });
            const message = {
                id: key,
                ack: 0,
                body: text,
                from,
                to: chat.id,
                local: true,
                self: 'out',
                t: Math.floor(Date.now() / 1000),
                isNewMsg: true,
                type: 'chat',
                ...window.require('WAWebGetEphemeralFieldsMsgActionsUtils').getEphemeralFields(chat),
            };
            const [local, submitted] = window.require('WAWebSendMsgChatAction').addAndSendMsgToChat(chat, message);
            await local;
            await submitted;
            const keyId = serialized(key);
            const actual = keyId ? messages.get(keyId) : null;
            const id = serialized(actual?.id);
            if (!id) throw Object.assign(new Error(), { name: 'SentMessageUnavailable' });
            return { id };
        } catch (error) {
            return { error: errorInfo(error, 'send') };
        }
    }

    return { poll, send };
})
