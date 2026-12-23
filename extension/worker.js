const HOST = 'org.anchorworkspaces.host';
const MAX_URL = 32 * 1024; // a page can give itself a huge address; it must not break the connection
let port = null;

const wait = (ms) => new Promise((done) => setTimeout(done, ms));

async function open(tabs, frame) {
  const place = frame ? { left: frame.x, top: frame.y, width: frame.w, height: frame.h } : {};
  try {
    return (await chrome.windows.create({ url: tabs, ...place })).id;
  } catch (error) {
    // Chrome refuses a place that is off screen, such as on a monitor that was unplugged.
    if (!frame) throw error;
    return (await chrome.windows.create({ url: tabs })).id;
  }
}

async function close(windowId) {
  await chrome.windows.remove(windowId);
  for (let tries = 0; tries < 50; tries++) {
    try {
      await chrome.windows.get(windowId);
    } catch {
      return; // gone
    }
    await wait(200);
  }
  throw new Error('still open; a page may be asking whether to leave');
}

async function handle({ cmd, tabs, frame, windowId }) {
  if (cmd === 'list') {
    const windows = await chrome.windows.getAll({ populate: true, windowTypes: ['normal'] });
    return windows.map((w) => ({
      id: w.id,
      tabs: w.tabs.map((t) => (t.pendingUrl || t.url).slice(0, MAX_URL)),
      frame: { x: w.left, y: w.top, w: w.width, h: w.height },
      incognito: w.incognito,
    }));
  }
  if (cmd === 'open') return open(tabs, frame);
  if (cmd === 'close') return close(windowId);
  throw new Error(`unknown command ${cmd}`);
}

function connect() {
  if (port) return;
  port = chrome.runtime.connectNative(HOST);
  port.onDisconnect.addListener(() => {
    void chrome.runtime.lastError; // app not running; the alarm retries
    port = null;
  });
  port.onMessage.addListener(async (message) => {
    let reply;
    try {
      reply = { id: message.id, ok: true, data: (await handle(message)) ?? null };
    } catch (error) {
      reply = { id: message.id, ok: false, data: String(error) };
    }
    port?.postMessage(reply);
  });
}

chrome.alarms.create('reconnect', { periodInMinutes: 0.5 });
chrome.alarms.onAlarm.addListener(connect);
chrome.runtime.onStartup.addListener(connect);
chrome.runtime.onInstalled.addListener(connect);
connect();
