const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
let listing = { groups: [], setup: [], error: null, document_app: "" };
let editing = null; // { id, rows: [{ saved, ticked, window, title, used_by }] }

// Tab addresses and titles come from web pages: textContent only.
function el(tag, text, props = {}) {
  const node = Object.assign(document.createElement(tag), props);
  if (text !== undefined) node.textContent = text;
  return node;
}

function button(text, onclick) {
  return el("button", text, { type: "button", onclick });
}

async function run(command, args) {
  $("error").textContent = "";
  document.body.classList.add("busy");
  try {
    return await invoke(command, args);
  } catch (error) {
    $("error").textContent = String(error);
    throw error;
  } finally {
    document.body.classList.remove("busy");
  }
}

async function refresh() {
  listing = await invoke("list_groups");
  $("setup").replaceChildren(...listing.setup.map((step) => el("li", step)));
  if (listing.error) {
    $("error").textContent = `The groups file could not be read, so saving is disabled. ${listing.error}`;
  }
  $("new").disabled = $("save").disabled = Boolean(listing.error);
  $("groups").replaceChildren(...listing.groups.map(groupRow));
}

function groupRow({ group, status, problem }) {
  const row = el("li");
  const close = (decision) => run("close_group", { id: group.id, decision });
  row.append(
    el("strong", group.name), " ", el("span", status), " ",
    button("Open", () => run("open_group", { id: group.id })),
    button("Close", () => close("ask")),
    button("Edit", () => edit(group)),
  );
  if (!problem) return row;
  const box = el("div", undefined, { className: "notice" });
  box.append(...problem.messages.map((m) => el("p", m)));
  if (problem.extra_tabs.length) {
    const tabs = el("ul");
    tabs.append(...problem.extra_tabs.map((tab) => el("li", tab)));
    box.append(
      el("p", "These tabs were added since the group was saved:"), tabs,
      button("Update group, then close", () => close("update")),
      button("Keep that window open", () => close("keep")),
      button("Close without saving them", () => close("close")),
    );
  } else {
    box.append(button("Retry", () =>
      problem.action === "close" ? close("ask") : run("open_group", { id: group.id })));
  }
  row.append(box);
  return row;
}

function pathKey(item) {
  return item.kind === "Document" ? "path" : "folder" in item ? "folder" : null;
}

function itemRow(row) {
  const { item } = row.saved;
  const li = el("li");
  const label = el("label");
  const box = el("input", undefined, { type: "checkbox", checked: row.ticked });
  box.onchange = () => { row.ticked = box.checked; };
  const key = pathKey(item);
  const name = { VsCode: "VS Code", FileManager: "Folder" }[item.kind] ?? item.kind;
  label.append(box, " ", el("b", item.kind === "App" ? item.app : name), " ");
  if (key) label.append(el("span", item[key] || "no folder chosen"));
  if (row.title) label.append(" ", el("small", row.title));
  const others = listing.groups.filter(({ group }) => group.id !== editing.id && row.used_by?.includes(group.id));
  if (others.length) label.append(" ", el("em", `used by ${others.map(({ group }) => group.name).join(", ")}`));
  li.append(label);
  if (key) {
    li.append(button("Change", async () => {
      const path = await run("pick_path", { file: key === "path" });
      if (path) { item[key] = path; drawItems(); }
    }));
  }
  if (item.kind === "Chrome") {
    const tabs = el("ul");
    item.tabs.forEach((tab, index) => {
      const entry = el("li", tab);
      entry.append(button("Remove", () => {
        item.tabs.splice(index, 1);
        if (!item.tabs.length) editing.rows.splice(editing.rows.indexOf(row), 1);
        drawItems();
      }));
      tabs.append(entry);
    });
    li.append(tabs);
  }
  return li;
}

function drawItems() {
  $("items").replaceChildren(...editing.rows.map(itemRow));
}

const plain = (saved) => ({ saved, ticked: true });

// A new group starts with the windows no other group uses; an update with the group's own.
async function snapshotRows(id) {
  const { rows, chrome_error } = await run("snapshot");
  const own = rows.some((row) => row.used_by.includes(id));
  for (const row of rows) row.ticked = own ? row.used_by.includes(id) : !row.used_by.length;
  if (chrome_error) $("error").textContent = `Chrome's tabs could not be read: ${chrome_error}.`;
  return { rows, chrome_error };
}

function showEditor(group, rows) {
  editing = { id: group.id, rows };
  $("editor-title").textContent = group.id ? "Edit group" : "New group";
  $("name").value = group.name;
  $("close-others").checked = group.close_others;
  $("update").hidden = !group.id;
  drawItems();
  $("list").hidden = true;
  $("editor").hidden = false;
}

function showList() {
  editing = null;
  $("editor").hidden = true;
  $("list").hidden = false;
}

function edit(group) {
  showEditor(group, structuredClone(group.items).map(plain));
}

async function saveScreen() {
  if (listing.error || editing) return; // never throw away an edit in progress
  const { rows } = await snapshotRows("");
  showEditor({ id: "", name: "", close_others: false }, rows);
}

$("new").onclick = saveScreen;
$("cancel").onclick = showList;
$("update").onclick = async () => {
  const { rows, chrome_error } = await snapshotRows(editing.id);
  // Without Chrome its saved tabs would silently disappear from the group.
  const kept = chrome_error ? editing.rows.filter((row) => row.saved.item.kind === "Chrome") : [];
  if (kept.length) $("error").textContent += " The saved tabs were kept.";
  editing.rows = [...kept, ...rows];
  drawItems();
};
$("add-file").onclick = async () => {
  const path = await run("pick_path", { file: true });
  if (!path) return;
  editing.rows.push(plain({ item: { kind: "Document", app: listing.document_app, path }, frame: null }));
  drawItems();
};
$("editor").onsubmit = async (event) => {
  event.preventDefault();
  const rows = editing.rows.filter((row) => row.ticked);
  const group = {
    id: editing.id,
    name: $("name").value.trim(),
    close_others: $("close-others").checked,
    items: rows.map((row) => row.saved),
  };
  await run("save_group", { group, windows: rows.map((row) => row.window ?? null) });
  showList();
};

listen("changed", refresh);
listen("save-screen", saveScreen);
window.addEventListener("focus", refresh);
// Chrome connects, and windows close, without telling this screen.
setInterval(() => { if (!editing && !document.hidden) refresh(); }, 5000);
refresh();
