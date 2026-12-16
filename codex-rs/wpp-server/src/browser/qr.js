(function readPairingQr(origin, beforeRefresh = false) {
    if (window !== window.top || location.origin !== origin) return { status: 'unavailable' };

    let state = window.__cooldexPairingQr;
    function dispose() {
        if (state) state.observer.disconnect();
        delete window.__cooldexPairingQr;
        state = null;
    }
    function markChanges(records) {
        // The marker can change before React repaints; its value is never read.
        if (state && records.some(record => record.type === 'attributes' && record.attributeName === 'data-ref')) {
            state.waiting = true;
        }
    }
    function suspendQr(link) {
        if (state) state.waiting = true;
        // A scan can leave the unpaired screen before synchronization. Keep the listener,
        // but never treat that transition as permission to refresh the QR.
        return { status: !beforeRefresh && link.state === 'checking' ? 'pending' : 'unavailable' };
    }

    try {
        let link = window.__cooldexWhatsApp.linkState();
        if (link.synced) {
            dispose();
            return { status: 'synced' };
        }
        if (!link.unpaired || (beforeRefresh && link.pairing !== 'UNPAIRED_IDLE')) {
            return suspendQr(link);
        }

        const holder = document.querySelector('[data-ref]');
        if (!holder) {
            if (state) state.waiting = true;
            return { status: 'pending' };
        }
        if (!state) {
            state = { holder: new WeakRef(holder), canvas: null, previous: null, waiting: false, observer: null };
            state.observer = new MutationObserver(markChanges);
            state.observer.observe(holder, { attributes: true, attributeFilter: ['data-ref'] });
            window.__cooldexPairingQr = state;
        } else if (state.holder.deref() !== holder) {
            state.observer.disconnect();
            state.holder = new WeakRef(holder);
            state.canvas = null;
            state.waiting = true;
            state.observer.observe(holder, { attributes: true, attributeFilter: ['data-ref'] });
        } else {
            markChanges(state.observer.takeRecords());
        }

        const canvas = holder.querySelector('canvas');
        if (!(canvas instanceof HTMLCanvasElement) || !canvas.width || !canvas.height || canvas.width > 2048 || canvas.height > 2048) {
            state.waiting = true;
            return { status: 'pending' };
        }
        if (state.canvas && state.canvas.deref() !== canvas) state.waiting = true;
        state.canvas = new WeakRef(canvas);
        const data = canvas.toDataURL('image/png');
        if (!data.startsWith('data:image/png;base64,') || data.length > 'data:image/png;base64,'.length + Math.ceil(1024 * 1024 / 3) * 4) {
            return { status: 'interrupted' };
        }
        const blank = document.createElement('canvas');
        blank.width = canvas.width;
        blank.height = canvas.height;
        if (data === blank.toDataURL('image/png')) {
            state.waiting = true;
            return { status: 'pending' };
        }
        if (link.pairing === 'UNPAIRED_IDLE') {
            // Retain the last painted pixels, including when no viewer has read them yet.
            state.previous = data;
            state.waiting = true;
            return { status: 'pending' };
        }
        if (state.waiting && data === state.previous) {
            return { status: 'pending' };
        }

        link = window.__cooldexWhatsApp.linkState();
        if (link.synced) {
            dispose();
            return { status: 'synced' };
        }
        if (!link.unpaired) {
            return suspendQr(link);
        }
        if (link.pairing === 'UNPAIRED_IDLE') {
            state.previous = data;
            state.waiting = true;
            return { status: 'pending' };
        }
        markChanges(state.observer.takeRecords());
        if (document.querySelector('[data-ref]') !== holder || holder.querySelector('canvas') !== canvas ||
            (state.waiting && data === state.previous)) return { status: 'pending' };
        state.previous = data;
        state.waiting = false;
        return { status: 'image', data };
    } catch (_) {
        if (state) state.waiting = true;
        return { status: 'interrupted' };
    }
})
