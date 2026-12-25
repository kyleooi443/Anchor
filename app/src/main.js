import { webAddress } from "./address.js";
import { once } from "./once.js";

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

document.body.classList.toggle("mac", navigator.platform.startsWith("Mac"));

const $ = (id) => document.getElementById(id);
let listing = { groups: [], setup: [], error: null };
let shown = ""; // the listing on screen, as text
let selected = null; // id of the group on the right
let working = ""; // what is being opened or closed now
let heard = 0; // times that changed
let editing = null; // { id, name, rows: [{ saved, ticked, window, title, used_by, expanded, draft, problem }] }

// Tab addresses and titles come from web pages: textContent only.
function el(tag, text, props = {}) {
  const node = Object.assign(document.createElement(tag), props);
  if (text !== undefined) node.textContent = text;
  return node;
}

function button(text, onclick) {
  return el("button", text, { type: "button", onclick });
}

// Own drawings: Apple's symbols may not be used outside its platforms.
const ICONS = {
  Chrome: '<circle cx="9" cy="9" r="7"/><path d="M2 9h14M9 2c4.5 4 4.5 10 0 14M9 2c-4.5 4-4.5 10 0 14"/>',
  VsCode: '<path d="M6 5 2 9l4 4M12 5l4 4-4 4"/>',
  Terminal: '<rect x="2" y="3" width="14" height="12" rx="2.5"/><path d="m5 7 2 2-2 2M9.5 11H13"/>',
  FileManager: '<path d="M2 5.5A1.5 1.5 0 0 1 3.5 4H7l1.5 2h6A1.5 1.5 0 0 1 16 7.5v5A1.5 1.5 0 0 1 14.5 14h-11A1.5 1.5 0 0 1 2 12.5z"/>',
  Document: '<path d="M4 3.5A1.5 1.5 0 0 1 5.5 2H10l4 4v8.5a1.5 1.5 0 0 1-1.5 1.5h-7A1.5 1.5 0 0 1 4 14.5zM10 2v4h4"/>',
  App: '<rect x="2" y="3" width="14" height="12" rx="2.5"/><path d="M2 6.5h14"/>',
};

const appIcons = new Map(); // app: promise of its image address, or null

function icon(item) {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("viewBox", "0 0 18 18");
  svg.setAttribute("aria-hidden", "true");
  svg.innerHTML = ICONS[item.kind];
  const app = "app" in item ? `App ${item.app}` : item.kind;
  if (!appIcons.has(app)) appIcons.set(app, invoke("item_icon", { item }).catch(() => null));
  appIcons.get(app).then((src) => { if (src) svg.replaceWith(el("img", undefined, { src, alt: "" })); });
  return svg;
}

function describe(item) {
  if (item.kind === "Chrome") return ["Browser", ["No tabs: just opens the browser", "1 tab"][item.tabs.length] ?? `${item.tabs.length} tabs`];
  const explorer = document.body.classList.contains("mac") ? "Finder" : "File Explorer";
  if (item.kind === "App") return [{ Code: "Visual Studio Code", Finder: explorer }[item.app] ?? item.app, ""];
  const name = { VsCode: "Visual Studio Code", FileManager: "Folder" }[item.kind] ?? item.kind;
  // The home folder as macOS writes it.
  return [name, item[pathKey(item)]?.replace(/^\/Users\/[^/]+/, "~") || "No folder: just opens the app"];
}

// Two lines, cut with an ellipsis; hovering shows the whole text.
function words(title, detail) {
  const box = el("span", undefined, { className: "grow" });
  box.append(el("span", title, { className: "clip" }));
  if (detail) box.append(el("span", detail, { className: "clip caption", title: detail, style: "margin: 0" }));
  return box;
}

// The groups file being unreadable matters until it is fixed; other messages only until the next step.
function clearError() {
  $("error").textContent = listing.error ? `The groups file could not be read, so saving is off. ${listing.error}` : "";
}

async function run(command, args) {
  clearError();
  document.body.classList.add("busy");
  try {
    return await invoke(command, args);
  } catch (error) {
    $("error").textContent = String(error);
    $("error").scrollIntoView({ block: "nearest" });
    throw error;
  } finally {
    document.body.classList.remove("busy");
  }
}

// Opens or closes. The rest of the window stays usable meanwhile, and the user can cancel.
async function act(command, args) {
  if (working) return;
  clearError();
  setWorking(command === "open_group" ? "Opening…" : "Closing…");
  const start = heard;
  try {
    await invoke(command, args);
  } catch (error) {
    $("error").textContent = String(error);
  }
  if (heard === start) setWorking(""); // it was refused; a job says itself when it ends
  refresh(); // another job, started from the menu bar, may still run
}

function setWorking(step) {
  const changed = Boolean(working) !== Boolean(step);
  working = step ?? "";
  heard++;
  $("working").hidden = !working;
  $("working-step").textContent = working;
  $("cancel-work").disabled = working === "Stopping…";
  if (changed) draw();
}

const refresh = once(async () => {
  const start = heard;
  const next = await invoke("list_groups");
  // An answer older than the last news would take Cancel away, or show a job that is over.
  if (heard === start) setWorking(next.working);
  show(next);
});

function show(next) {
  const text = JSON.stringify({ ...next, working: null });
  if (text === shown) return; // redrawing would lose the keyboard focus
  shown = text;
  listing = next;
  $("setup").replaceChildren(...listing.setup.map(stepCard));
  if (listing.error) clearError();
  draw();
}

function stepCard({ title, detail, settings }) {
  const card = el("div", undefined, { className: "notice" });
  card.append(el("strong", title), el("p", detail));
  if (settings) card.append(button("Open System Settings", () => run("open_settings", { page: settings })));
  return card;
}

const DAY = 24 * 60 * 60 * 1000;
let checked = -DAY; // when GitHub was last asked for a new version

// Being offline is no reason to disturb anyone: the next look at Anchor asks again.
async function checkUpdate() {
  if (performance.now() - checked < DAY) return;
  checked = performance.now();
  try {
    const version = await invoke("check_update");
    $("new-version").replaceChildren(...(version ? [updateCard(version)] : []));
  } catch {
    checked = -DAY;
  }
}

function updateCard(version) {
  const mac = document.body.classList.contains("mac");
  const card = el("div", undefined, { className: "notice" });
  const detail = el("p", mac ? "Download it, then replace Anchor in your Applications folder." : "Anchor closes and opens again when it’s done. Your groups stay.");
  const update = button(mac ? "Open Download Page" : "Update", async () => {
    if (!mac) detail.textContent = "Downloading the update…";
    update.disabled = true;
    // Not run(): a download that stalls must not block the window.
    await invoke("install_update").catch(() => { detail.textContent = "The update didn’t finish. You can try again."; });
    update.disabled = false;
  });
  card.append(el("strong", `Anchor ${version} is available`), detail, update,
    button("Later", () => $("new-version").replaceChildren()));
  return card;
}

let back = -1; // the button in the details that had the keyboard focus, counted from the last

function draw() {
  const focused = document.activeElement;
  const inList = $("groups").contains(focused);
  const buttons = () => [...$("detail").querySelectorAll("button")].reverse();
  // While something opens or closes the buttons are off, so the place is kept until they are back.
  if (focused !== document.body) back = buttons().indexOf(focused);
  // Saving waits too: it would be refused while windows open or close.
  $("new").disabled = $("save").disabled = $("update").disabled = Boolean(listing.error || working);
  if (!listing.groups.some(({ group }) => group.id === selected)) selected = listing.groups[0]?.group.id ?? null;
  $("groups").replaceChildren(...listing.groups.map(({ group, status }) => {
    const row = button("", () => { selected = group.id; draw(); });
    row.className = "plain group";
    row.setAttribute("aria-current", group.id === selected);
    row.append(el("span", undefined, { className: `dot ${status.split(" ")[0]}` }), words(group.name, sentence(status)));
    const li = el("li");
    li.append(row);
    return li;
  }));
  const current = listing.groups.find(({ group }) => group.id === selected);
  $("detail").replaceChildren(...(current ? groupDetail(current) : [emptyState()]));
  if (inList) $("groups").querySelector("[aria-current=true]")?.focus();
  else if (back >= 0) buttons()[back]?.focus();
}

const sentence = (text) => text[0].toUpperCase() + text.slice(1);

function emptyState() {
  const box = el("div", undefined, { className: "empty" });
  const start = button("Save Current Windows…", saveScreen);
  start.className = "primary";
  start.disabled = Boolean(listing.error || working);
  box.append(el("img", undefined, { src: "icon.png", alt: "" }), el("h1", "No Groups Yet"),
    el("p", `Open the windows you use together, then save them as a group. Open or close them all here or from the ${document.body.classList.contains("mac") ? "menu bar" : "taskbar"}.`), start);
  return box;
}

function groupDetail({ group, status, problem, windows, items: states }) {
  // With an item, only that one.
  const close = (decision, item = null) => act("close_group", { id: group.id, item, decision });
  const open = (item = null) => act("open_group", { id: group.id, item });
  const action = (text, onclick, props) => Object.assign(button(text, onclick), { disabled: Boolean(working) }, props);
  const header = el("div", undefined, { className: "header" });
  const title = el("div", undefined, { className: "grow" });
  title.append(el("h1", group.name, { title: group.name }), el("span", sentence(status), { className: "caption" }));
  const main = status === "open" ? action("Close All", () => close("ask")) : action("Open All", () => open());
  main.className = "primary";
  header.append(title, action("Edit…", () => edit(group, windows)));
  if (status === "partly open" || status === "unknown") header.append(action("Close All", () => close("ask")));
  header.append(main);

  const items = el("ul", undefined, { className: "card" });
  items.append(...group.items.map(({ item }, index) => {
    const li = el("li", undefined, { className: "row" });
    const [name, detail] = describe(item);
    const runs = states[index] === "yes";
    const state = { yes: "Running", no: "Not running", background: "Running, no window" }[states[index]] ?? "Not known";
    li.append(icon(item), words(name, detail),
      el("span", undefined, { className: `dot ${runs ? "open" : ""}` }), el("span", state, { className: "caption state" }),
      action(runs ? "Close" : "Open", () => runs ? close("ask", item) : open(item), { ariaLabel: `${runs ? "Close" : "Open"} ${name}` }));
    return li;
  }));
  if (!problem) return [header, items];

  const about = problem.item ?? null;
  const box = el("div", undefined, { className: "notice" });
  box.append(...problem.messages.map((m) => el("p", m)));
  if (problem.extra_tabs.length) {
    box.append(el("strong", problem.extra_tabs.length === 1 ? "Save this new tab before closing?" : `Save these ${problem.extra_tabs.length} new tabs before closing?`),
      ...problem.extra_tabs.slice(0, 5).map((tab) => el("p", tab, { className: "caption clip", title: tab })),
      ...(problem.extra_tabs.length > 5 ? [el("p", `and ${problem.extra_tabs.length - 5} more`, { className: "caption" })] : []),
      action("Save and Close", () => close("update", about), { className: "primary" }),
      action("Don’t Save", () => close("close", about)),
      action("Keep Browser Open", () => close("keep", about)));
  } else {
    box.append(action("Try Again", () => problem.action === "close" ? close("ask", about) : open(about)));
  }
  return [header, box, items];
}

function pathKey(item) {
  return item.kind === "Document" ? "path" : "folder" in item ? "folder" : null;
}

function itemRow(row) {
  const { item } = row.saved;
  const li = el("li");
  const label = el("label", undefined, { className: "row" });
  const box = el("input", undefined, { type: "checkbox", checked: row.ticked });
  box.onchange = () => { row.ticked = box.checked; };
  // An app that can also open a folder. Without one it just opens.
  const opener = item.kind === "App" && { Code: "VsCode", Terminal: "Terminal", Finder: "FileManager" }[item.app];
  const key = opener ? "folder" : pathKey(item);
  const [name, detail] = describe(item);
  const others = listing.groups.filter(({ group }) => group.id !== editing.id && row.used_by?.includes(group.id));
  const used = others.length ? `Used by ${others.map(({ group }) => group.name).join(", ")}` : "";
  label.append(box, icon(item), words(name, [detail, row.title, used].filter(Boolean).join(" · ")));
  if (key) {
    label.append(button(item[key] ? "Change…" : "Choose Folder…", async () => {
      const current = editing;
      if (key === "path") {
        const picked = await run("pick_document");
        if (!picked) return;
        row.saved.item = picked;
      } else {
        const folder = await run("pick_folder");
        if (!folder) return;
        row.saved.item = { kind: opener || item.kind, folder };
      }
      if (editing === current) drawItems();
    }));
  }
  li.append(label);
  if (item.kind === "Chrome") {
    const box = el("details", undefined, { className: "tabs", open: Boolean(row.expanded) });
    box.ontoggle = () => { row.expanded = box.open; };
    const tabs = el("ul");
    item.tabs.forEach((tab, index) => {
      const entry = el("li");
      const remove = button("Remove", () => {
        item.tabs.splice(index, 1);
        drawItems();
      });
      remove.className = "plain";
      remove.setAttribute("aria-label", `Remove ${tab}`);
      entry.append(el("span", tab, { className: "grow clip caption", title: tab, style: "margin: 0" }), remove);
      tabs.append(entry);
    });
    box.append(el("summary", "Show tabs"), tabs, tabForm(row));
    li.append(box);
  }
  return li;
}

function tabForm(row) {
  const line = el("div", undefined, { className: "row" });
  const field = el("input", undefined, { className: "grow", value: row.draft ?? "", placeholder: "github.com", spellcheck: false });
  field.setAttribute("aria-label", "Address of the new tab");
  field.oninput = () => { row.draft = field.value; };
  field.onkeydown = (event) => {
    if (event.key !== "Enter") return;
    event.preventDefault(); // it would save the group
    addTab(row);
  };
  line.append(field, button("Add Tab", () => addTab(row)));
  if (!row.problem) return line;
  field.setAttribute("aria-invalid", true);
  const box = el("div");
  box.append(line, el("p", row.problem, { className: "caption", role: "alert" }));
  return box;
}

const tabField = (row) => $("items").children[editing.rows.indexOf(row)].querySelector(".tabs input");

// Adds the address in the row's field. If it is not one, says so and keeps it.
function addTab(row) {
  const address = webAddress(row.draft ?? "");
  row.problem = address ? "" : "Add a web address, such as github.com.";
  row.expanded = true;
  if (address) {
    row.saved.item.tabs.push(address);
    row.draft = "";
  }
  drawItems();
  tabField(row).focus();
  return Boolean(address);
}

function drawItems() {
  $("items").replaceChildren(...editing.rows.map(itemRow));
  $("none").hidden = editing.rows.length > 0;
}

const plain = (saved) => ({ saved, ticked: true });

// A new group starts with the windows no other group uses; an update with the group's own.
async function snapshotRows(id) {
  $("looking").hidden = false;
  const { rows, chrome_error } = await run("snapshot").finally(() => { $("looking").hidden = true; });
  const own = rows.some((row) => row.used_by.includes(id));
  for (const row of rows) row.ticked = own ? row.used_by.includes(id) : !row.used_by.length;
  if (chrome_error) $("error").textContent = `The browser's tabs could not be read: ${chrome_error}.`;
  return { rows, chrome_error };
}

function showEditor(group, rows) {
  editing = { id: group.id, name: group.name, rows };
  $("editor-title").textContent = group.id ? "Edit Group" : "New Group";
  $("name").value = group.name;
  $("close-others").checked = group.close_others;
  $("update").hidden = $("delete").hidden = !group.id;
  drawItems();
  $("detail").hidden = true;
  $("sidebar").inert = true; // choosing another group would lose the edit
  $("new-version").hidden = true; // so would updating
  $("editor").hidden = false;
  editing.start = typed();
  $("name").focus();
}

// What the user would lose by leaving.
const typed = () => JSON.stringify([$("name").value, $("close-others").checked,
  editing.rows.map(({ saved, ticked, draft }) => [saved, ticked, draft ?? ""])]);

function ask(title, text, yes, no = "Cancel") {
  $("confirm-title").textContent = title;
  $("confirm-text").textContent = text;
  $("confirm-yes").textContent = yes;
  $("confirm-no").textContent = no;
  $("confirm").returnValue = ""; // Escape would leave the last answer
  $("confirm").showModal();
  // The last question can report its closing late, while this one is already open.
  return new Promise((done) => { $("confirm").onclose = () => { if (!$("confirm").open) done($("confirm").returnValue === "yes"); }; });
}

async function leave() {
  const current = editing;
  if (!current || $("confirm").open) return;
  if (typed() !== current.start && !await ask("Discard your changes?", "This group has changes you haven’t saved.", "Discard", "Keep Editing")) return;
  if (editing === current) showList();
}

function showList() {
  editing = null;
  clearError(); // it was about the edit
  $("editor").hidden = true;
  $("sidebar").inert = false;
  $("new-version").hidden = false;
  $("detail").hidden = false;
}

function edit(group, windows) {
  showEditor(group, structuredClone(group.items).map((saved, index) => ({ ...plain(saved), window: windows[index] })));
}

// Adds a row for something that may not be open now.
async function addWindow(kind) {
  const current = editing;
  let item = null;
  if (kind === "Chrome") {
    item = { kind, tabs: [] };
  } else if (kind === "App") {
    item = await run("pick_app");
  } else if (kind === "Document") {
    item = await run("pick_document");
  } else {
    const folder = await run("pick_folder");
    if (folder) item = { kind, folder };
  }
  if (!item || editing !== current) return; // cancelled, or the editor was closed meanwhile
  const row = { ...plain({ item, frame: null }), expanded: true };
  editing.rows.push(row);
  drawItems();
  if (item.kind === "Chrome") tabField(row).focus();
}

async function saveScreen() {
  if (listing.error || editing || working || document.body.classList.contains("busy")) return; // never throw away an edit in progress
  const { rows } = await snapshotRows("");
  if (editing) return;
  showEditor({ id: "", name: "", close_others: false }, rows);
}

$("new").onclick = saveScreen;
$("cancel").onclick = leave;
$("update").onclick = async () => {
  const current = editing;
  if (!current) return;
  const { rows, chrome_error } = await snapshotRows(current.id);
  if (editing !== current) return; // left meanwhile: these rows are not for the group shown now
  // Without the browser its saved tabs would silently disappear from the group.
  const kept = chrome_error ? editing.rows.filter((row) => row.saved.item.kind === "Chrome") : [];
  if (kept.length) $("error").textContent += " The saved tabs were kept.";
  // A saved folder or file that no window shows now can be ticked again, without choosing it again.
  const found = new Set(rows.map((row) => JSON.stringify(row.saved.item)));
  const away = editing.rows.filter(({ saved: { item } }) => pathKey(item) && item[pathKey(item)] && !found.has(JSON.stringify(item)))
    .map((row) => ({ saved: row.saved, ticked: false, title: "not open now" }));
  editing.rows = [...kept, ...rows, ...away];
  drawItems();
};
$("add").onchange = () => {
  const kind = $("add").value;
  $("add").value = "";
  addWindow(kind);
};
// On Windows an arrow key picks from a closed list at once; open it so the user can choose.
$("add").onkeydown = (event) => {
  if (!event.key.startsWith("Arrow") || !$("add").showPicker) return;
  event.preventDefault();
  $("add").showPicker();
};
$("delete").onclick = async () => {
  if (!editing || $("confirm").open) return;
  if (!await ask(`Delete “${editing.name}”?`, "Its open windows stay open. You can’t undo this.", "Delete") || !editing) return;
  await run("delete_group", { id: editing.id });
  showList();
  await refresh();
};
$("editor").onsubmit = async (event) => {
  event.preventDefault();
  if (!editing) return;
  // The return key still reaches the form while a picker is open.
  if (document.body.classList.contains("busy") || working) return;
  const rows = editing.rows.filter((row) => row.ticked);
  // An address left in its field was meant to be saved too.
  const unfinished = ({ saved: { item }, draft }) => item.kind === "Chrome" && draft?.trim();
  if (rows.some((row) => unfinished(row) && !addTab(row))) return;
  const group = {
    id: editing.id,
    name: $("name").value.trim(),
    close_others: $("close-others").checked,
    items: rows.map((row) => row.saved),
  };
  const id = await run("save_group", { group, windows: rows.map((row) => row.window ?? null) });
  showList();
  await refresh();
  if (listing.groups.some((known) => known.group.id === id)) selected = id;
  draw();
};

window.addEventListener("keydown", (event) => {
  if (event.key === "Escape" && editing && !$("confirm").open) {
    event.preventDefault(); // it would also close the question
    if (!event.repeat) leave();
  }
  if (event.key.toLowerCase() === "n" && (event.metaKey || event.ctrlKey)) {
    event.preventDefault();
    saveScreen();
  }
});

listen("changed", ({ payload }) => show(payload));
listen("working", ({ payload }) => setWorking(payload));
$("cancel-work").onclick = () => { setWorking("Stopping…"); invoke("cancel"); };
listen("select", ({ payload }) => { selected = payload; draw(); });
listen("save-screen", saveScreen);
window.addEventListener("focus", () => { refresh(); checkUpdate(); });
// The browser connects, and windows close, without telling this screen.
setInterval(() => { if (!editing && !document.hidden) refresh(); }, 5000);
refresh();
checkUpdate();
