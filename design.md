# Anchor: first version design (Mac and Windows)

Changed 2026-12-24: the app is named Anchor. On Mac it reads and controls Chrome with AppleScript, so the Chrome extension described below is only used on Windows.

Status: waiting for approval. Date: 2026-12-24. Revised after three reviews. Nothing here is tested beyond detection on one Mac.

## Why
People who juggle several kinds of work want to open one saved set of apps with one tap, and close it to free RAM. Free and open source. Mac and Windows.

## What it does
- A menu bar (Mac) or tray (Windows) icon lists groups as open, partly open or closed.
- **Save:** shows what is open, already ticked, including Chrome tabs. The user unticks, names the group and saves.
- **Open:** opens what is missing, reuses matching windows, places them, lists failures with Retry. Other groups stay open unless "close the other groups" is on. It never closes windows that belong to no group.
- **Close:** closes only that group's windows, keeping any that another open group uses. If tabs were added, ask: update, keep open or close. An app left with no windows is asked to quit. Nothing is force quit. A cancelled or stuck close stops and is reported.
- **Update:** groups change only on Update or edit. The previous version is kept.
- Groups are a local file. Nothing leaves the computer. A group is not portable between Mac and Windows in version 1.

## Which window is which
While running, remember the IDs of windows the app opened or matched. After a restart, match VS Code by folder, files by path, Chrome by shared tabs. If unsure, do not close. A window on another desktop or in full screen is reported, never duplicated or moved. If it cannot be detected, version 1 supports one desktop and says so.

## What gets restored
| Item | Mac | Windows |
|---|---|---|
| Chrome tabs (one profile, no incognito, tab groups or pins) | our Chrome extension | same extension |
| VS Code folder | confirmed by the user at save | same |
| PDF or document | file path from the window (Preview confirmed) | user picks the file |
| Terminal folder | detected | user sets it |
| File manager folder | Finder, untested | Explorer, untested |
| Other apps | the app, or its file if reported | the app only |

Terminal commands, form input, scroll position and unsaved work are not restored. A window with several tabs is closed only if all of them belong to the group.

## Chrome extension
Chrome tabs come from a small extension that talks to the app (native messaging), the same on both systems. Developers load it by hand during testing. Public users need it from the Chrome Web Store and must approve it.

## Install and permissions
- Mac: the user grants window control. macOS 27.3 moved this setting, so test on 27.3 as well as 27.2. Public release needs an Apple Developer account (paid yearly) and notarization.
- Windows: unsigned apps trigger SmartScreen warnings or are blocked. Signing and reputation need a plan before public release.
- Neither cost applies to the first test on the developer's own computer.

## Not in version 1
Other browsers, autosave, accounts, sync, moving windows between desktops, full-screen windows.

## Would make it a failure
Duplicate windows, a saved group changing by itself, or lost work.

## Approaches
1. **Tauri (picked):** shared screens and group format; window code written per system. Light on RAM. Needs Rust.
2. **Native Swift plus a separate Windows app:** simplest on Mac, twice the app work.
3. **Electron:** easiest for web developers, much more RAM.

## Order of work
1. Mac: the extension reads and reopens tabs; open, match, place and close VS Code and Chrome windows.
2. Three groups, then the pass mark.
3. Preview, Terminal, Finder.
4. Windows: the same checks, run by the user.

**Pass mark (each system):** 19 of 20 switches between three groups give the correct windows and tabs, with no duplicates and no manual fixing.

## Left to the builder
Screen layout, file format, per-app waits and timeouts.
