<p align="center"><img src="header.png" alt="Anchor" width="640"></p>

Anchor is a free, open source tool that saves the windows you have open as a group. Open the whole group in one click when you need it, and close it when you're done to free up memory. This is an early version, so expect some rough edges.

I made it because designing, coding and online classes each need different apps, tabs and folders.

A group can hold:

- browser windows with their tabs (Google Chrome, Mac only for now)
- VS Code projects
- Terminal and Finder folders
- documents and most other apps

**Anchor works on Mac. The Windows version is still being worked on**: the code is there, but it isn't ready for everyday use. If you try it, please [tell me what breaks](https://github.com/kyleooi443/Anchor/issues).

## Install

There's no download yet. You need [Git](https://git-scm.com), [Rust](https://rustup.rs) and [Node](https://nodejs.org).

On Windows, first install the [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) with **Desktop development with C++** ticked. Windows 10 may also need [WebView2](https://developer.microsoft.com/microsoft-edge/webview2/), which Windows 11 already has.

```bash
git clone https://github.com/kyleooi443/Anchor.git
cd Anchor/app
npm install
```

**Mac**

```bash
npm run tauri build -- --debug --bundles app
open src-tauri/target/debug/bundle/macos/Anchor.app
```

Anchor then asks for permission to move windows and use your browser. If you rebuild it, remove Anchor from that permission list and add it again.

**Windows (in progress)**

```bash
npm run tauri dev
```

## Use

1. Open the windows you want together.
2. Click the anchor in the menu bar (the tray on Windows), then **Save Current Windows…**
3. Untick what you don't need and give the group a name.

Your groups are now in that menu, ready to open or close. **Edit Groups…** shows which apps are running, and opens or closes them one at a time.

## Good to know

- Anchor reopens windows, not unsaved work. Save first.
- It only sees the current desktop, and skips full-screen windows.
- Tabs are saved for Google Chrome only. Other browsers open as apps, without their tabs.
- Anchor asks GitHub for a new version when it opens, and once a day after that. Nothing is installed until you choose to update.

## Contributing

Anchor is yours to use, change and share. Bug reports and pull requests are welcome, especially from Windows users. The exception is `landing`, the website: changes to that folder aren't accepted. If it helps you, a star helps others find it.

Run the tests with `cargo test --lib` in `app/src-tauri` and `node --test` in `app`.

[MIT license](LICENSE)
