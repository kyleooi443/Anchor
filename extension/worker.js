const HOST = 'org.workspacegroups.host';
let port = null;

async function handle({ cmd, tabs, frame, windowId }) {
  if (cmd === 'list') {
    const windows = await chrome.windows.getAll({ populate: true, windowTypes: ['normal'] });
    return windows.map((w) => ({
      id: w.id,
      tabs: w.tabs.map((t) => t.pendingUrl || t.url),
      frame: { x: w.left, y: w.top, w: w.width, h: w.height },
      incognito: w.incognito,
    }));
  }
  if (cmd === 'open') {
    const place = frame ? { left: frame.x, top: frame.y, width: frame.w, height: frame.h } : {};
    return (await chrome.windows.create({ url: tabs, ...place })).id;
  }
  if (cmd === 'close') return chrome.windows.remove(windowId);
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
