"use strict";

const desktop = document.getElementById("desktop");
const context = desktop.getContext("2d", { alpha: false });
const displayLabel = document.getElementById("display");
const statusLabel = document.getElementById("status");
const handback = document.getElementById("handback");
const fullscreen = document.getElementById("fullscreen");
const reconnect = document.getElementById("reconnect");
const notice = document.getElementById("notice");
const labels = {
  connecting: "Conectando",
  readonly: "Somente leitura",
  control: "Você está no controle",
  offline: "Desconectado",
};

let socket = null;
let display = "";
let grant = null;
let drag = null;
let composing = false;
let noticeTimer;
let frameTimer;
let framePending = false;
let nextFrameAt = 0;

function updateFullscreen() {
  const active = !!document.fullscreenElement;
  fullscreen.hidden = !active && (!display || !document.fullscreenEnabled);
  fullscreen.querySelector("span").textContent = active
    ? "Sair da tela cheia"
    : "Tela cheia";
}

fullscreen.addEventListener("click", () => {
  const toggle = document.fullscreenElement
    ? document.exitFullscreen()
    : document.documentElement.requestFullscreen();
  toggle.catch(updateFullscreen);
});
document.addEventListener("fullscreenchange", updateFullscreen);

function showUnavailable() {
  if (!grant) return;
  notice.hidden = false;
  clearTimeout(noticeTimer);
  noticeTimer = setTimeout(() => {
    notice.hidden = true;
  }, 3000);
}

function focusDesktop() {
  if (grant && !desktop.hidden && document.activeElement === document.body) {
    desktop.focus({ preventScroll: true });
  }
}

function setState(nextDisplay, nextGrant) {
  const grantChanged = grant !== nextGrant;
  display = nextDisplay;
  grant = nextGrant;
  let state = socket ? "connecting" : "offline";
  if (display) state = grant ? "control" : "readonly";

  document.body.dataset.state = state;
  displayLabel.textContent = display ? ` · ${display}` : "";
  statusLabel.textContent = labels[state];
  handback.hidden = !grant;
  reconnect.hidden = state !== "offline";
  updateFullscreen();

  if (!grantChanged) return;
  dropCapture();
  composing = false;
  clearTimeout(noticeTimer);
  notice.hidden = true;
  if (grant) {
    desktop.tabIndex = 0;
    desktop.setAttribute("role", "application");
    focusDesktop();
  } else {
    desktop.blur();
    desktop.removeAttribute("tabindex");
    desktop.setAttribute("role", "img");
  }
}

function scheduleFrame() {
  clearTimeout(frameTimer);
  if (!display || document.hidden || framePending) return;
  // Count capture and decode time toward the frame period.
  frameTimer = setTimeout(
    () => {
      if (document.hidden || socket.readyState !== WebSocket.OPEN) return;
      framePending = true;
      nextFrameAt = performance.now() + 1000 / 15;
      socket.send(JSON.stringify({ type: "frame" }));
    },
    Math.max(0, nextFrameAt - performance.now()),
  );
}

async function receive(source, data) {
  if (socket !== source) return;
  if (typeof data === "string") {
    const message = JSON.parse(data);
    if (message.type === "unavailable") return showUnavailable();
    if (
      message.type !== "state" ||
      !/^:\d+$/.test(message.display) ||
      (message.grant !== null &&
        (!Number.isSafeInteger(message.grant) || message.grant <= 0))
    ) {
      return disconnect(source);
    }
    setState(message.display, message.grant);
  } else {
    const frame = await createImageBitmap(data);
    try {
      // A previous socket's decode may finish after a reconnect.
      if (socket !== source) return;
      if (frame.width !== desktop.width || frame.height !== desktop.height) {
        return disconnect(source);
      }
      context.drawImage(frame, 0, 0);
    } finally {
      frame.close();
    }
    framePending = false;
    if (desktop.hidden) {
      desktop.hidden = false;
      focusDesktop();
    }
  }
  scheduleFrame();
}

function disconnect(source) {
  if (!source || socket !== source) return;
  releaseHeld();
  source.close();
  socket = null;
  clearTimeout(frameTimer);
  framePending = false;
  nextFrameAt = 0;
  desktop.hidden = true;
  context.clearRect(0, 0, desktop.width, desktop.height);
  setState("", null);
}

function connect() {
  const url = new URL("socket", location.href);
  url.protocol = "ws:";
  const source = new WebSocket(url);
  socket = source;
  setState("", null);
  source.addEventListener("message", ({ data }) => {
    receive(source, data).catch(() => disconnect(source));
  });
  source.addEventListener("close", () => disconnect(source));
  source.addEventListener("error", () => disconnect(source));
}

reconnect.addEventListener("click", connect);
window.addEventListener("pagehide", () => disconnect(socket));
document.addEventListener("visibilitychange", () => {
  if (document.hidden) releaseHeld();
  scheduleFrame();
});

handback.addEventListener("click", () => {
  if (!grant) return;
  if (socket.readyState === WebSocket.OPEN) {
    socket.send(JSON.stringify({ type: "return", grant }));
  }
  setState(display, null);
});

function input(event) {
  if (grant && socket.readyState === WebSocket.OPEN) {
    socket.send(JSON.stringify({ type: "input", grant, event }));
  }
}

function point({ clientX, clientY }) {
  const rect = desktop.getBoundingClientRect();
  const x = Math.floor(((clientX - rect.left) * desktop.width) / rect.width);
  const y = Math.floor(((clientY - rect.top) * desktop.height) / rect.height);
  return {
    x: Math.max(0, Math.min(x, desktop.width - 1)),
    y: Math.max(0, Math.min(y, desktop.height - 1)),
  };
}

function dropCapture() {
  if (!drag) return;
  const { pointerId } = drag;
  drag = null;
  if (desktop.hasPointerCapture(pointerId)) {
    desktop.releasePointerCapture(pointerId);
  }
}

function releaseHeld() {
  composing = false;
  if (drag) {
    input({ type: "release" });
    dropCapture();
  }
}

window.addEventListener("blur", releaseHeld);
desktop.addEventListener("blur", releaseHeld);
for (const type of ["pointercancel", "lostpointercapture"]) {
  desktop.addEventListener(type, (event) => {
    if (event.pointerId === drag?.pointerId) releaseHeld();
  });
}

desktop.addEventListener("pointerdown", (event) => {
  if (!grant || !event.isPrimary || drag || event.button > 2) return;
  event.preventDefault();
  desktop.focus({ preventScroll: true });
  desktop.setPointerCapture(event.pointerId);
  drag = { pointerId: event.pointerId, button: event.button };
  input({ type: "button", ...point(event), button: event.button, down: true });
});

desktop.addEventListener("pointermove", (event) => {
  if (!grant || !event.isPrimary) return;
  if (drag && drag.pointerId !== event.pointerId) return;
  input({ type: "move", ...point(event) });
});

desktop.addEventListener("pointerup", (event) => {
  if (event.pointerId !== drag?.pointerId) return;
  input({ type: "button", ...point(event), button: drag.button, down: false });
  dropCapture();
});

desktop.addEventListener("contextmenu", (event) => {
  if (grant) event.preventDefault();
});

desktop.addEventListener(
  "wheel",
  (event) => {
    if (!grant) return;
    event.preventDefault();
    const dx = Math.sign(event.deltaX);
    const dy = Math.sign(event.deltaY);
    if (dx || dy) input({ type: "wheel", ...point(event), dx, dy });
  },
  { passive: false },
);

const modifiers = new Set([
  "Alt",
  "AltGraph",
  "CapsLock",
  "Control",
  "Fn",
  "FnLock",
  "Hyper",
  "Meta",
  "NumLock",
  "ScrollLock",
  "Shift",
  "Super",
  "Symbol",
  "SymbolLock",
]);

function sendKey(key, event) {
  input({
    type: "key",
    key,
    ctrl: !!event?.ctrlKey,
    alt: !!event?.altKey,
    shift: !!event?.shiftKey,
    meta: !!event?.metaKey,
  });
}

desktop.addEventListener("keydown", (event) => {
  const { key } = event;
  if (!grant || composing || event.isComposing || modifiers.has(key)) return;
  if (key === "Dead" || key === "Process") return;
  // Tab navigates the remote desktop. Escape returns to the local controls.
  if (key === "Escape") {
    if (!document.fullscreenElement) {
      event.preventDefault();
      handback.focus();
    }
    return;
  }
  event.preventDefault();
  if (!key || key === "Unidentified") return showUnavailable();
  const altGraph = event.getModifierState("AltGraph") && [...key].length === 1;
  sendKey(key, altGraph ? undefined : event);
});

desktop.addEventListener("compositionstart", () => {
  composing = !!grant;
});

desktop.addEventListener("compositionend", ({ data }) => {
  if (!composing) return;
  composing = false;
  for (const key of data) sendKey(key);
});

connect();
