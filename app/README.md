# Anchor

Save the windows you have open as a group, then open or close the whole group from the menu bar (Mac) or tray (Windows).

## Run it from source

You need [Rust](https://rustup.rs), Node and Google Chrome.

### Mac

1. In this folder, run `npm install`, then `npm run tauri build -- --debug --bundles app`.
2. Open `src-tauri/target/debug/bundle/macos/Anchor.app`.
3. Follow the steps it shows: allow it to arrange windows, and choose Allow when macOS asks about Chrome and Finder. A new build has to be allowed again.

No Chrome extension is needed.

### Windows

1. In this folder, run `npm install`, then `npm run tauri dev`.
2. In Chrome, open `chrome://extensions`, turn on Developer mode, choose Load unpacked and pick the `extension` folder next to this one. It connects within 30 seconds.

The first run adds a registry key under `HKCU\Software\Google\Chrome\NativeMessagingHosts` that tells Chrome how to reach the app.

## Use it

1. Open the windows for one kind of work.
2. Choose Save Current Windows, untick anything else, and name the group. Add Window adds what is not open now: a Chrome window with the addresses you type, an app, a folder or a document.
3. Open and Close are in the menu. Turn on "Close other groups when this opens" in a group to switch in one step.
4. To change or delete a group, select it and choose Edit. Deleting a group leaves its windows open.

## Limits

- One desktop, no full-screen windows, one Chrome profile, no incognito.
- Unsaved work, form input, scroll position and running commands are not restored.
- Windows: after restarting this app, it no longer knows which Terminal, Explorer and document windows belong to a group.

## Tests

`cargo test --lib` in `src-tauri`, and `node --test` in this folder.
