# How Nebula is put together

Nebula is a Cargo workspace with the engine on one side and the programs that host it on the other. The engine doesn't know whether it runs inside the desktop app, the Android app or the server: it asks the host for what depends on the platform and announces every change on an event bus.

```
crates/nebula-core   the engine, without Tauri
src-tauri            the desktop (Windows, Linux, macOS) and Android app (Tauri) on top of nebula-core
crates/nebula-server the headless server (axum): the interface in the browser and the APIs
crates/nebula-cli    the `nebula` command line: talks to nebula-server, or runs the engine itself for `nebula get`
src                  the interface (Svelte), shared by every host
```

## nebula-core

Everything that downloads and processes: the queue and the NNTP workers (`engine/`, `nntp.rs`, `yenc.rs`, with a single disk-writer thread in `disk.rs`), NZB parsing, post-processing with par2 and 7-Zip (`postproc.rs`, with the PAR2 sets in `par2.rs` and deobfuscation in `deobfuscate.rs`), the scheduler (`schedule.rs`) and per-server quotas (`quota.rs`), importing SABnzbd and NZBGet configurations and Prowlarr/NZBHydra2 indexers (`import.rs`), categories, debrid services, indexers, RSS, actions on finish, statistics, the Newznab and SABnzbd APIs, remote control, moving settings to another device, settings and their files, the log and the engine's translations (`locales/`).

It depends on tokio, reqwest and the like, never on Tauri; CI checks that `cargo build -p nebula-core` works and that `cargo tree -p nebula-core` has no `tauri`.

| Module | What it is |
|---|---|
| `engine/` | `Engine`: the queue, the history and the workers. Created with `Engine::new(platform, paths, settings)` and started with `start()`. Its methods are spread over modules by subject: `queue` (adding, removing, ordering), `job` (one download inside), `servers` (which ones can be used and for what), `dispatch` (which article is next and what to do with the answer), `worker` (one connection), `pp` (what post-processing needs), `history`, `saved` (the queue on disk), `sampler` (what is looked at every half second), `views` (what is shown) and `limiter`. The disk and the network are never touched with the state locked. |
| `conns.rs` | How many connections each server may open and when: one until it lets us in, fewer if it refuses some, and none until the old ones close after changing a server. |
| `par2.rs` | Reads `.par2` files to know which set each one belongs to and which files it describes. An NZB can bring several sets, with files called anything: what counts is the identifier inside them, not the name. |
| `postproc.rs` | Verifies and repairs every set, extracts in a temporary folder and moves the result to the destination in one go. What it had moved is written down, so it can go on after a cut. |
| `facade.rs` | What the interfaces ask for that isn't a plain queue call (preview an NZB, search an indexer, save an NZB, test an action…). The app's commands are one-line wrappers around it, and the server and the CLI will use the same methods. |
| `bus.rs` | The event bus (below). |
| `platform.rs` | The `Platform` trait (below) and `Headless`, the host with no interface. |
| `rt.rs` | `rt::spawn`: launches a task on the host's tokio runtime (`rt::set_handle`) or on one of its own if there is none. |
| `secrets.rs` | How passwords and API keys are stored in `config.json`: DPAPI on Windows, base64 on Android (the file lives in the app's private folder), ChaCha20-Poly1305 elsewhere, with the key in the system's keyring (desktop) or in `<data>/secret.key` (600). If the key can't be read or saved, passwords aren't written in the clear: saving fails and says so. |
| `store.rs` | The files in the data folder: written whole or not at all, with a `.bak` of the ones that can't be rebuilt (settings, web user, pairings), and never treating a file that can't be read as one that doesn't exist. `lock_dir` keeps a second Nebula out of the same folder. |
| `transfer.rs` | Moving the settings to another device: over the local network with a short QR code (address and one-time key), or whole inside a QR code or a text. Importing updates and adds, never deletes. |
| `tools.rs` | Where par2 and 7-Zip are: the paths in the settings (`par2Path`, `sevenZipPath`), the bundled ones (the `tools` folder on Windows, next to the executable on Linux and macOS, inside the APK on Android) or the system ones (`par2`, `7zz`/`7z`/`7za`) found in `PATH`. |
| `sys.rs` | Free disk space on each system. |

Code that only exists on one system stays in the same file behind `#[cfg(windows)]`, `#[cfg(unix)]` or `#[cfg(target_os = "android")]`.

## The event bus

The engine announces changes with `bus::emit(Event::…)`; whoever shows them subscribes with `bus::subscribe()`. It's a tokio `broadcast` channel: a slow listener loses the oldest events (it gets `Lagged`) instead of slowing the engine down.

`Event` is a serializable enum. `name()` gives the name the interface listens to and `payload()` its data as JSON, the same names and data the app used to send directly:

| Event | Data |
|---|---|
| `queue` | The queue snapshot (`Snapshot`), at most twice a second and only when something changed. |
| `history` | — (the interface asks for the history again). |
| `stats` | — (there are new figures in the indexer statistics). |
| `log` | A log line. |
| `toast` | `{kind, message}` for a notice in the interface. |
| `open-items` | `.nzb` files or links to open in the add window. |
| `clipboard-nzb` | NZB links found in the clipboard. |
| `settings` | The whole settings, every time they change, from wherever it is. |
| `rss` | — (the RSS state changed). |
| `api-status` | Whether the API is listening and on which addresses. |
| `power-countdown`, `power-cancelled` | The power-off countdown. |
| `transfer-received`, `transfer-delivered`, `transfer-closed` | Settings arriving from another device, or taken by one, and the end of the wait. |
| `remote-status`, `remote-devices`, `remote-pair-request`, `remote-pair-closed` | The PC side of remote control. |
| `remote-pair-code`, `remote-state`, `remote-queue`, `remote-history` | The phone side of remote control. |

Serialized, an event is `{"event": "<name>", "payload": …}`.

## Platform

What the engine needs from its host and depends on the system goes through the `Platform` trait. Every method has a default that does nothing, so a host only implements what it has:

| Method | In the app |
|---|---|
| `notify` | The system's notification. |
| `notify_power` | Notification for the power-off countdown, with a Cancel button on Windows. |
| `queue_status` | Tray tooltip on the desktop; the persistent notification that keeps downloads alive on Android. |
| `keep_awake` | Keeps the computer from going to sleep (`awake.rs`). |
| `serves_api` | Whether the host serves the Newznab and SABnzbd APIs itself, as nebula-server does. If not, the engine opens the API port. |
| `tray_paused`, `refresh_power` | Texts and check marks of the tray menu. |
| `show_main` | Shows the main window. |
| `power_window` | Opens or closes the small countdown window. |
| `supports_power`, `power_action` | Shut down, sleep or hibernate. |
| `set_association`, `set_autostart` | Open `.nzb` files with Nebula and start with the system. |

## The app (src-tauri)

`src-tauri` keeps only what needs Tauri: windows, the tray, the commands the interface calls, the Windows integration (`winint.rs`: registry, notifications, clipboard), the Linux and macOS integration (`unixint.rs`: autostart, `.nzb` association, notifications, power, clipboard; `keychain.rs` keeps the password key in the system keyring), keeping the computer awake (`awake.rs`), the Android plugin (`android.rs`, with its Kotlin half in `gen/android/app/src/main/java/com/nebula/downloader`; `QrScanner.kt` is the QR reader) and the updater. On start it:

1. Gives the engine Tauri's runtime (`rt::set_handle`).
2. Subscribes to the bus and forwards every event to the interface with `app.emit(event.name(), event.payload())`.
3. Creates the engine with `TauriPlatform` (`os.rs`), its `Platform` implementation.

The package is still called `nebula`, so the executable is still `nebula.exe` and the Android library `libnebula_lib.so`.

On Android, the window (`MainActivity.kt`) and the engine have different lives. Swiping Nebula away with downloads running destroys the window, but the process stays because of the foreground service (`KeepAliveService.kt`). The next window takes over from the one that was closed. While there's no window, events aren't sent, and while one is opening or closing nothing is sent to Android's main thread (`WINDOW` in `android.rs`): the queue between them is short and only that thread empties it.

## The server (crates/nebula-server)

A binary with axum on top of nebula-core, with `Headless` as its platform. See [SERVER.md](SERVER.md) for how to use it.

| File | What it is |
|---|---|
| `main.rs` | Options (clap), the data folder, starting the engine, and stopping cleanly on SIGTERM/Ctrl+C. |
| `auth.rs` | The web user (argon2 hash and HMAC-signed session cookies), the code to create it and the admin key, in `auth.json`. |
| `listen.rs` | The connections: how many at a time, and closing the ones that don't say anything. |
| `rpc.rs` | `POST /api/v1/invoke/<command>`: the app's command names mapped to the same engine and facade calls. |
| `http.rs` | The routes: sign in, commands, events over WebSocket and SSE, the Newznab/SABnzbd APIs (`api::handle_http`, the same handler as the app's API port) and the interface embedded with rust-embed. |

## The interface

Components talk to the engine only through `src/lib/transport.js`: `invoke(command, args)` and `listen(event, handler)`. Inside the app it's Tauri's IPC; in a browser (nebula-server) it's `fetch` to `/api/v1/invoke/…` and one shared WebSocket for the events, which reconnects by itself and then sends a `reconnected` event so the interface reloads the queue and the settings.

Settings are changed with `saveSettings({name: value})` (`patch_settings`), which sends only what changes. The engine applies one change at a time over the current settings and announces the result with the `settings` event, so two windows or devices never undo each other's changes. `save_settings`, which replaces everything, stays for scripts.

`src/lib/platform.js` says where the interface runs (`isDesktopApp`, `isAndroid`, `isServer`, `isMobile`), and components use it to hide what doesn't apply: window controls, tray, clipboard, updater and opening files exist only in the app; the phone layout is used on Android and in a narrow browser.

`src/lib/settingsNav.js` is the index of the Settings screen: a few categories, each with subcategories made of one or more sections. Desktop and phone share it: the desktop menu unfolds the subcategories, and on the phone each one is a page. Each section is a component in `src/views/settings/` (`index.js` lists them), and `src/views/Settings.svelte` has the menu, the search box and the page. To add an option, put a `SettingRow` in its section, or inside `SettingMore` if hardly anyone needs it; the search box finds it by its label, description and `keywords`. `SettingNumber`, `SettingPath` and `SettingSecret` are the controls for numbers, folders and keys. `openSettings('section')` opens Settings at a section from anywhere.

## Tests

| Where | What |
|---|---|
| Inside each module | The pieces, without a network. |
| `crates/nebula-core/tests` | The engine from the NZB to the finished file, against `dev/nntp-bench`, with every kind of failure it can fake: cuts, refused connections, rejected logins, missing or damaged articles, answers that never come. Also debrid services, indexers, RSS and actions against simulated servers. |
| `crates/nebula-server`, `crates/nebula-cli` | Signing in and the commands over HTTP; `nebula get` as a real process. |
| `dev/ui-test.mjs` | The interface in Chrome: every screen in the 12 languages, on a desktop and on a phone, and nebula-server opened by its IP address. |
| `dev/app-test.mjs` | The packaged app on Windows, Linux and macOS: opens an `.nzb`, downloads it, repairs it and extracts it. |
| `dev/android-test.mjs` | The Android app in an emulator, including closing and reopening it in the middle of a download. |

CI runs all of them on every push ([RELEASING.md](RELEASING.md)).

## Data

Splitting the engine out of the app didn't change any file: `config.json`, `queue.json`, `history.json` and the rest are read and written exactly as before, in the same folder (`%APPDATA%\Nebula` on Windows, the app's private folder on Android, or `NEBULA_DATA_DIR`). nebula-server uses the same files in its own data folder, plus `auth.json` and, outside Windows, `secret.key`. Next to `config.json`, `auth.json` and `remote.json` there is a `.bak` with the previous version; a file that turned out to be damaged is kept as `<name>.damaged-<date>`.
