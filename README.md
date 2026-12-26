<div align="center">

<img src="src/assets/logo.svg" width="96" alt="Nebula Usenet logo">

# Nebula Usenet

**A modern Usenet (NZB) client for Windows, Linux, macOS, Android and servers.**<br>
Search all your indexers, download over NNTP or debrid, repair and extract automatically, all from one fast, dark, animated app. An alternative to SABnzbd and NZBGet.

[![Latest release](https://img.shields.io/github/v/release/Comasss/nebula-usenet?label=release&color=7c5cff)](https://github.com/Comasss/nebula-usenet/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/Comasss/nebula-usenet/total?color=22c3e6)](https://github.com/Comasss/nebula-usenet/releases)
[![Build](https://img.shields.io/github/actions/workflow/status/Comasss/nebula-usenet/build.yml?branch=main&label=build)](https://github.com/Comasss/nebula-usenet/actions/workflows/build.yml)
![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20Linux%20%7C%20macOS%20%7C%20Android%20%7C%20Server-555)
[![License: AGPL v3](https://img.shields.io/badge/license-AGPL%20v3-blue)](LICENSE)

[**Download**](#download) · [First steps](#first-steps) · [Features](#features) · [Guides](#guides) · [Contributing](CONTRIBUTING.md)

<img src="https://github.com/Comasss/nebula-usenet/raw/screenshots/downloads.png" alt="Nebula Usenet: Downloads view with live speed graph, queue and post-processing" width="900">

</div>

## Download

From the [latest Release](https://github.com/Comasss/nebula-usenet/releases/latest):

| For | File |
|---|---|
| **Windows** 10 and 11 | `Nebula_<version>_x64-setup.exe`, or `_x64_portable.exe` to use it without installing |
| **Linux** with a desktop | `Nebula_<version>_linux_x86_64.AppImage`, or the `.deb` for Debian, Ubuntu and derivatives ([how](docs/DESKTOP.md)) |
| **macOS** 11 or later | `Nebula_<version>_macos_universal.dmg` ([the first time needs an extra step](docs/DESKTOP.md#installing)) |
| **Android** 7 or later | `Nebula_<version>_android_arm64.apk` ([more](docs/ANDROID.md)) |
| **Servers and NAS** | The Docker image `ghcr.io/comasss/nebula` ([how](docs/DOCKER.md)), or `nebula-server_<version>_linux_x64` / `_arm64` ([how](docs/SERVER.md)) |
| **The terminal** | `nebula_<version>_linux_x64` / `_arm64` ([how](docs/CLI.md)) |

par2 and 7-Zip come inside the apps and the Docker image. The apps [update themselves](docs/UPDATING.md) or tell you when there's a new version.

## First steps

You need an account with a **Usenet provider** (or a [debrid service](docs/DEBRID.md)) and, to search, one with an **indexer** such as NZBGeek or NZBFinder.

1. Open Nebula. A short wizard asks for your provider's server, user and password, and for your indexer's address and API key. If you're coming from SABnzbd or NZBGet, you can [import them](docs/IMPORT.md) instead.
2. Search for something and press **Download**, or add a `.nzb`: with the button, by dragging it onto the window, by opening it, or by copying its link.
3. Nebula downloads it, checks it, repairs it if needed and extracts it into your downloads folder.

On a server or a NAS:

```bash
docker run -d --name nebula -p 5080:5080 -e PUID=1000 -e PGID=1000 -e TZ=Europe/Madrid \
  -v /path/to/nebula:/config -v /path/to/downloads:/downloads ghcr.io/comasss/nebula:latest
docker logs nebula    # shows the link to create your user
```

## Features

- **Fast downloads**: many connections with several requests in flight, backup servers, a quota per server, and downloads that go on where they were after a cut or a restart.
- **Repair and extraction**: PAR2 (fetching only the recovery blocks it needs) and RAR, 7z and ZIP. A download that couldn't be completed is never shown as finished.
- **Search** in all your Newznab indexers at once, with repeated releases grouped together.
- **[Debrid](docs/DEBRID.md)**: TorBox and Premiumize, as the default method or for the downloads you choose.
- **[Sonarr, Radarr](docs/SABNZBD.md) and [Prowlarr](docs/API.md)**: Nebula works as a SABnzbd download client and as a single Newznab indexer with all of yours.
- **[Categories](docs/CATEGORIES.md)**, each with its folder, method, priority and post-processing.
- **[Automatic downloads by RSS](docs/RSS.md)**, with rules you can preview.
- **[Scheduler, duplicates, unwanted files, pre-check…](docs/DOWNLOADING.md)**
- **[Actions on finish](docs/ACTIONS.md)**: Discord, Telegram, ntfy, webhooks, scripts, or shutting the computer down.
- **[Control from your phone](docs/REMOTE.md)**: the Android app shows and manages the downloads of your computer or server.
- **[Your settings on another device](docs/SETTINGS-QR.md)** with a QR code.
- **[From the terminal](docs/CLI.md)**: `nebula queue`, `nebula tui`, or `nebula get file.nzb` without any server.
- **Statistics** of each server and indexer, a **history** you can search, and **12 languages**.

| Search every indexer at once | Statistics per server and indexer | History, retries and repairs |
|:---:|:---:|:---:|
| <img src="https://github.com/Comasss/nebula-usenet/raw/screenshots/search.png" alt="Search across several Newznab indexers with merged duplicates"> | <img src="https://github.com/Comasss/nebula-usenet/raw/screenshots/stats.png" alt="Success rate statistics per NNTP server and debrid service"> | <img src="https://github.com/Comasss/nebula-usenet/raw/screenshots/history.png" alt="History with completed and failed downloads and retry actions"> |

<p align="center"><img src="https://github.com/Comasss/nebula-usenet/raw/screenshots/android.png" alt="Nebula Usenet on Android: downloads, search and statistics" width="760"></p>

<sub>Screenshots use demo data.</sub>

## Guides

| Installing | Using it | Connecting it |
|---|---|---|
| [Linux and macOS](docs/DESKTOP.md) | [Download options](docs/DOWNLOADING.md) | [Sonarr and Radarr (SABnzbd API)](docs/SABNZBD.md) |
| [Android](docs/ANDROID.md) | [Categories](docs/CATEGORIES.md) | [Prowlarr and others (Newznab API)](docs/API.md) |
| [Docker, Unraid, Synology](docs/DOCKER.md) | [RSS](docs/RSS.md) | [Control from your phone](docs/REMOTE.md) |
| [nebula-server](docs/SERVER.md) | [Debrid](docs/DEBRID.md) | [HTTPS and reverse proxies](docs/HTTPS.md) |
| [Moving from SABnzbd or NZBGet](docs/IMPORT.md) | [Actions on finish](docs/ACTIONS.md) | [Command line](docs/CLI.md) |
| [Updating](docs/UPDATING.md) | [Settings on another device](docs/SETTINGS-QR.md) | |

**Something isn't working?** [Troubleshooting](docs/TROUBLESHOOTING.md).

For developers: [contributing](CONTRIBUTING.md), [architecture](docs/ARCHITECTURE.md), [publishing a version](docs/RELEASING.md), [benchmarks](docs/BENCHMARKS.md) and [security](SECURITY.md).

## License

Nebula Usenet is free software under the [GNU Affero General Public License v3.0](LICENSE). Copyright © 2026 Genis.

- You can use it, study it, modify it and share it, also commercially.
- If you distribute it, modified or not, it has to be under the same license and with its source code available.
- If you modify it and offer it to others over the network (`nebula-server`, for example), they have to be able to get the source code of your version. Put its address in `SOURCE_URL`, in `src/views/settings/About.svelte`.
- Modified versions have to keep the author attribution in **Settings → About**. The exact terms are in [NOTICE](NOTICE), with an exception that lets you distribute builds that include 7-Zip.

It comes without any warranty. Versions up to 1.13.0 were published under the PolyForm Noncommercial License 1.0.0. If you need other terms, for example to include it in a closed-source product, open an issue.

7-Zip, par2cmdline-turbo, zxing-cpp and the icons keep their own licenses: they're listed in [NOTICE](NOTICE), with their texts in [`licenses/`](licenses) and in **Settings → About**.
