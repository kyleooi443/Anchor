<p align="center"><img src="header.png" alt="Anchor" width="640"></p>

Anchor is a free, open source tool that saves the windows you have open as a group. Open the whole group in one click when you need it, and close it when you're done to free up memory. This is an early version, so expect some rough edges.

I made it because designing, coding and online classes each need different apps, tabs and folders.

A group can hold:

- Chrome windows with their tabs
- VS Code projects
- Terminal and Finder folders
- documents and most other apps

**Mac works. Windows is written but untested**, so if you try it there, please [tell me what breaks](https://github.com/kyleooi443/Anchor/issues).

## Install

There's no download yet. You need [Rust](https://rustup.rs), [Node](https://nodejs.org) and Chrome.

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

Anchor then asks for permission to move windows and use Chrome. If you rebuild it, remove Anchor from that permission list and add it again.

**Windows**

```bash
npm run tauri dev
```

Then open `chrome://extensions`, turn on Developer mode, click **Load unpacked** and pick the `extension` folder.

## Use

1. Open the windows you want together.
2. Click the anchor in the menu bar (the tray on Windows), then **Save Current Windows…**
3. Untick what you don't need and give the group a name.

Your groups are now in that menu, ready to open or close.

## Good to know

- Anchor reopens windows, not unsaved work. Save first.
- It only sees the current desktop, and skips full-screen windows.
- Tabs are saved for Chrome only.

## Contributing

Anchor is yours to use, change and share. Bug reports and pull requests are welcome, especially from Windows users. The exception is `landing`, the website: changes to that folder aren't accepted. If it helps you, a star helps others find it.

Run the tests with `cargo test --lib` in `app/src-tauri` and `node --test` in `app`.

[MIT license](LICENSE)
