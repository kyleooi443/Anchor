# Workspace Groups

Save the windows you have open as a group, then open or close the whole group from the menu bar (Mac) or tray (Windows).

## Run it from source

You need [Rust](https://rustup.rs), Node and Google Chrome.

1. In this folder, run `npm install`, then `npm run tauri dev`.
2. Mac: allow the app you ran that from, such as Terminal, in System Settings > Privacy & Security > Device Control and Data Access (System & App Protection Override from macOS 27.3). Then run it again.
3. In Chrome, open `chrome://extensions`, turn on Developer mode, choose Load unpacked and pick the `extension` folder next to this one. It connects within 30 seconds.

The first run adds a small file that tells Chrome how to reach the app:
`~/Library/Application Support/Google/Chrome/NativeMessagingHosts/org.workspacegroups.host.json` on Mac, a registry key under `HKCU\Software\Google\Chrome\NativeMessagingHosts` on Windows.

## Use it

1. Open the windows for one kind of work.
2. Choose Save current windows, untick anything else (including the Terminal or VS Code window running this app), and name the group.
3. Open and Close are in the menu. Turn on "Close the other groups" in a group to switch in one step.

## Limits

- One desktop, no full-screen windows, one Chrome profile, no incognito.
- Unsaved work, form input, scroll position and running commands are not restored.
- Windows: after restarting this app, it no longer knows which Terminal, Explorer and document windows belong to a group.

## Tests

`cargo test --lib` in `src-tauri`.
