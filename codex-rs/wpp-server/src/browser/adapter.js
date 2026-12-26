// Adaptation of whatsapp-web.js 1.34.7 (Copyright 2019 Pedro S Lopez,
// Apache-2.0; https://github.com/wwebjs/whatsapp-web.js), with full-ID handling
// adapted from its v1.34.8 fix (commit 58ddf1561cd783d6a548fa812eb70a05944604b4).
// Media resolution follows v1.34.8, restricted to fresh direct replies.
(function createAdapter(targetNumber) {
    const pending = [];
    let state = 'idle';
    let failure = null;
    let initializing = null;
    let generation = 0;
    let wasUnpaired = false;
    let chat;
    let identities;
    let messages;
    let quotedMessages;
    let listener;
    let freshMedia = new WeakSet();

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

    function isCurrent(epoch) {
        try {
            return generation === epoch && window.require('WAWebSocketModel').Socket.hasSynced === true;
        } catch (_) {
            return false;
        }
    }

    function reset() {
        generation++;
        freshMedia = new WeakSet();
        pending.length = 0;
        if (messages && listener && typeof messages.off === 'function') {
            try { messages.off('add', listener); } catch (_) {}
        }
        chat = identities = messages = quotedMessages = listener = undefined;
        initializing = null;
        failure = null;
        state = 'idle';
    }

    function inspectReply(msg, epoch) {
        if (!isCurrent(epoch) || !identities) return;
        // Check the resolved chat and direction before examining message contents.
        const id = msg?.id;
        const remote = serialized(id?.remote);
        if (id?.fromMe !== false || !identities.has(remote)) return;
        if (msg.isStatusV3 || msg.broadcast || msg.isViewOnce) return;
        const media = msg.type === 'image' || msg.type === 'document';
        if (!media && msg.type !== 'chat') return;
        const messageId = serialized(id);
        if (!messageId) return;
        if (!msg.serialize().quotedMsg) return;
        const quotedId = quotedMessages.getQuotedMsgObj(msg)?.id;
        if (quotedId?.fromMe !== true || !identities.has(serialized(quotedId.remote))) return;
        const fullQuotedId = serialized(quotedId);
        if (!fullQuotedId) return;
        if (media) {
            if (!msg.mediaData || (msg.caption != null && typeof msg.caption !== 'string')) return;
            return { id: messageId, quoted_id: fullQuotedId, attachment_kind: msg.type, text: msg.caption ?? '' };
        }
        if (msg.mediaObject || msg.caption || typeof msg.body !== 'string' || !msg.body) return;
        return { id: messageId, quoted_id: fullQuotedId, text: msg.body };
    }

    function acceptMessage(msg, epoch) {
        try {
            const reply = inspectReply(msg, epoch);
            if (!reply) return;
            if (reply.attachment_kind) freshMedia.add(msg);
            pending.push(reply);
        } catch (error) {
            failure = errorInfo(error, 'quote');
            state = 'error';
        }
    }

    async function download(request, limit) {
        try {
            const epoch = generation;
            if (!isCurrent(epoch) || state !== 'ready') return null;
            const msg = messages.get(request.id);
            if (!freshMedia.delete(msg)) return null;
            function matches() {
                if (!isCurrent(epoch) || state !== 'ready' || messages.get(request.id) !== msg) return false;
                const reply = inspectReply(msg, epoch);
                return reply?.id === request.id && reply.quoted_id === request.quoted_id &&
                    reply.attachment_kind === request.kind && reply.text === request.text;
            }
            if (!matches() || msg.mediaData.mediaStage === 'REUPLOADING') return null;
            if (msg.size != null && (!Number.isSafeInteger(msg.size) || msg.size <= 0 || msg.size > limit)) return null;
            await msg.downloadMedia({ isUserInitiated: true, downloadEvenIfExpensive: true, rmrReason: 1 });
            if (!matches()) return null;
            const stage = msg.mediaData.mediaStage;
            if (stage.includes('ERROR') || stage === 'FETCHING' || stage === 'REUPLOADING') return null;
            const media = msg.mediaObject;
            const cached = media?.filehash && window.require('WAWebMediaInMemoryBlobCache').InMemoryMediaBlobCache.get(media.filehash);
            const blob = cached || media?.mediaBlob?.forceToBlob();
            if (!(blob instanceof Blob) || !blob.size || blob.size > limit) return null;
            const bytes = new Uint8Array(await blob.arrayBuffer());
            if (!matches()) return null;
            const chunks = [];
            for (let i = 0; i < bytes.length; i += 16384) {
                chunks.push(String.fromCharCode(...bytes.subarray(i, i + 16384)));
            }
            const filename = typeof msg.filename === 'string' && msg.filename.length <= 255 ? msg.filename : null;
            return { kind: request.kind, data_base64: btoa(chunks.join('')), filename };
        } catch (_) {
            return null;
        }
    }

    function onAdd(msg, epoch) {
        if (!isCurrent(epoch) || !identities) return;
        if (!msg?.isNewMsg) return;
        // Ciphertext can become ordinary text later; never request a resend.
        if (msg.type === 'ciphertext') {
            if (msg.id?.fromMe === false && identities.has(serialized(msg.id?.remote))) {
                msg.once('change:type', value => acceptMessage(value, epoch));
            }
            return;
        }
        acceptMessage(msg, epoch);
    }

    async function initialize(epoch) {
        try {
            const widFactory = window.require('WAWebWidFactory');
            const phone = widFactory.createWid(`${targetNumber}@c.us`);
            const phoneId = serialized(phone);
            if (!directId(phoneId)) throw Object.assign(new Error(), { name: 'InvalidTargetIdentity' });
            const result = await window.require('WAWebQueryExistsJob').queryWidExists(phone);
            if (!isCurrent(epoch)) throw Object.assign(new Error(), { name: 'NotReady' });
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
            if (!isCurrent(epoch)) throw Object.assign(new Error(), { name: 'NotReady' });
            if (!selected || !ids.has(serialized(selected.id))) throw Object.assign(new Error(), { name: 'TargetChatUnavailable' });

            chat = selected;
            identities = ids;
            messages = collections.Msg;
            quotedMessages = quoteUtils;
            listener = msg => onAdd(msg, epoch);
            messages.on('add', listener);
            state = 'ready';
            failure = null;
        } catch (error) {
            if (generation === epoch) {
                failure = errorInfo(error, 'initialize');
                state = 'error';
            }
        } finally {
            if (generation === epoch) initializing = null;
        }
    }

    function linkState() {
        let synced = false;
        let pairing = null;
        try {
            synced = window.require('WAWebSocketModel').Socket.hasSynced === true;
        } catch (_) {
            // The authenticated socket model need not be loaded on the QR screen.
        }
        try {
            pairing = window.require('WAWebBackendEventBus').BackendEventBus.socketState;
        } catch (_) {
            // An absent pre-auth module is not evidence of either link state.
        }
        const unpaired = !synced && (pairing === 'UNPAIRED' || pairing === 'UNPAIRED_IDLE');
        let link = 'checking';
        if (synced) link = 'linked';
        else if (unpaired) link = 'unpaired';
        return { state: link, synced, unpaired, pairing: unpaired ? pairing : null };
    }

    function poll() {
        const link = linkState();
        if (link.unpaired && !wasUnpaired) {
            reset();
            wasUnpaired = true;
        } else if (link.synced) {
            wasUnpaired = false;
        }
        return { ...link, target_error: failure, messages: link.synced ? pending.splice(0) : [] };
    }

    async function prepare() {
        if (state === 'error') reset();
        const epoch = generation;
        if (!isCurrent(epoch)) return { error: { stage: 'initialize', name: 'NotReady', code: null } };
        if (state !== 'ready') {
            if (!initializing) initializing = Promise.resolve().then(() => initialize(epoch));
            await initializing;
        }
        if (!isCurrent(epoch)) return { error: { stage: 'initialize', name: 'NotReady', code: null } };
        return state === 'ready' ? { ready: true } : { error: failure };
    }

    async function startPairing(beforeRefresh) {
        try {
            const link = linkState();
            if (!link.unpaired) return { state: link.state };
            if (link.pairing === 'UNPAIRED_IDLE') {
                if (beforeRefresh().status !== 'pending') throw Object.assign(new Error(), { name: 'QrSnapshotUnavailable' });
                await window.require('WAWebBackendEventBus').BackendEventBus.triggerRefreshQR();
            }
            return { state: linkState().state };
        } catch (error) {
            return { error: errorInfo(error, 'pair') };
        }
    }

    function logout() {
        try {
            const socket = window.require('WAWebSocketModel').Socket;
            if (socket.hasSynced !== true) return { error: { stage: 'logout', name: 'NotReady', code: null } };
            const result = socket.logout();
            if (result && typeof result.catch === 'function') result.catch(() => {});
            reset();
            return { invoked: true };
        } catch (error) {
            return { error: errorInfo(error, 'logout') };
        }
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

    return { linkState, poll, prepare, startPairing, logout, send, download };
})
