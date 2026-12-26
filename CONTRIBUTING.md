# Contributing to Nebula

Bug reports and ideas go in [Issues](https://github.com/Comasss/nebula-usenet/issues). For a problem, include the version, the system and the lines of the log around it ([where it is](docs/TROUBLESHOOTING.md#where-things-are)). Security problems have [their own way](SECURITY.md).

Before a big change, open an issue to talk about it.

## Getting it running

You need Rust (stable), Node.js 22 and, for the desktop app, the system's dependencies: WebView2 and the MSVC build tools on Windows; [these packages](docs/DESKTOP.md#building) on Linux; the Xcode command line tools on macOS.

```bash
npm install
npx tauri dev                                   # the desktop app, with hot reload
```

The interface alone, in a browser, with made-up data:

```bash
npm run dev    # http://localhost:1420/dev/preview.html
```

It accepts `?lang=<code>`, `?setup` and `?feat` (the wizard), `?idxonly` (without downloads), `?add` and `?clipboard` (the add window), `?nodebrid`, `?via=debrid`, `?api`, `?norss`, `?accent=<name>` and `?many=2000` (a long history).

nebula-server and the command line:

```bash
npm run build                                   # the interface, into dist/
cargo run -p nebula-server -- --data-dir /tmp/nebula
cargo run -p nebula-cli -- --help
```

How the pieces fit together is in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Building the packages

```bash
npx tauri build                                 # Windows: the installer and target/release/nebula.exe
cargo build --release -p nebula-server          # after npm run build
cargo build --release -p nebula-cli
```

Linux and macOS: [docs/DESKTOP.md](docs/DESKTOP.md#building). Docker: [docs/DOCKER.md](docs/DOCKER.md#building-the-image).

Android needs the SDK, the NDK, Java 17 or later and `rustup target add aarch64-linux-android`:

```bash
export NDK_HOME=$ANDROID_HOME/ndk/<version>
src-tauri/gen/android/build-native-tools.sh     # 7-Zip and par2 for arm64, only once
npx tauri android build --apk --target aarch64
```

The launcher icon comes from `app-icon.svg` (`dev/android-icons.mjs`).

## Before opening a pull request

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
npm run check                                   # svelte-check
npm run build && cargo build -p nebula-server && npm run test:ui    # the interface in Chrome
```

CI runs the same on every push, and also builds the packages and tries them on each system ([docs/RELEASING.md](docs/RELEASING.md)).

- A bug fix comes with a test that fails without it. `crates/nebula-core/tests` downloads for real, from the NZB to the finished file, against `dev/nntp-bench`: a news server that can cut connections, refuse them, reject the password, lose or damage articles and ignore requests on purpose. The tests that repair and extract need `par2` and `7zz` or `7z` in the `PATH`.
- Comments and commit messages are in Spanish; the documentation, in English.
- Every new file starts with the same two lines as the others.

## Texts and translations

The interface's texts are in `src/locales/<code>.json` and the engine's in `crates/nebula-core/locales/<code>.json`. Spanish is the original. A new text needs all 12 languages: the tests check that every file has the same keys and variables.

- With `{n}`, the interface can have plural forms (`one`, `few`, `other`…). The engine can't: put the number at the end (“Missing articles: {n}”).
- To name a menu, use its own text (`settingsPath` in `src/lib/settingsNav.js`).
- To add a language, create both files and add it to `LANGUAGES` in `src/lib/i18n.svelte.js` and to `LOCALES` in `crates/nebula-core/src/i18n.rs`.

Corrections from native speakers are very welcome.

## Without real accounts

`dev/mock_nntp.py` publishes a folder on a simulated news server, writes its `.nzb` and serves it over HTTP. It can lose articles (`--missing`), limit the connections (`--max-conns`) and the speed (`--kbps`):

```bash
python dev/mock_nntp.py --src folder_to_publish --nzb test.nzb --missing 3 --kbps 1500
```

It's also a Newznab indexer at `http://127.0.0.1:8119/api` (key `testkey`, or `--indexer-key`), and it simulates **TorBox** and **Premiumize**: they receive the NZB, “download” for `--debrid-secs` seconds and serve the files (key `debridkey`, or `--debrid-key`). Start Nebula pointed at them:

```bash
export NEBULA_TORBOX_URL=http://127.0.0.1:8119/torbox/v1/api
export NEBULA_PREMIUMIZE_URL=http://127.0.0.1:8119/premiumize/api
export NEBULA_DATA_DIR=/tmp/nebula-test
npx tauri dev
```

Other tools in `dev/`:

| | |
|---|---|
| `sonarr_sim.py` | Does to a running Nebula what Sonarr does ([docs/SABNZBD.md](docs/SABNZBD.md#testing-it)). |
| `bench.py` | Compares Nebula with SABnzbd and NZBGet ([docs/BENCHMARKS.md](docs/BENCHMARKS.md)). |
| `ui-test.mjs`, `app-test.mjs`, `android-test.mjs` | What CI uses to try the interface, the desktop apps and the Android app. |

Two tests against the real world, which only run by hand:

```bash
# Connection to a news server, without credentials
NEBULA_PROBE=news.server.com:563:ssl cargo test -p nebula-core probe -- --ignored --nocapture
# An indexer
NEBULA_NEWZNAB=https://api.indexer.com NEBULA_NEWZNAB_KEY=key cargo test -p nebula-core live_indexer -- --ignored --nocapture
```

## License of what you send

Nebula is under the [AGPL v3](LICENSE) with the additional terms in [NOTICE](NOTICE). By sending a pull request you accept this:

- What you send is published under that same license. You keep the copyright on it.
- You also give Genis, the author of Nebula, permission to use it and publish it under other licenses: free of charge, worldwide, with no end date and not exclusive. That's what lets him offer Nebula on [other terms](README.md#license), for example for a closed-source product, without having to ask everyone who sent something.
- You wrote it, or its license allows all of this (MIT, for example). If a part isn't yours, say where it comes from.
