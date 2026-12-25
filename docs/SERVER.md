# nebula-server (Linux, NAS, headless)

> For Docker, Unraid and Synology, see [DOCKER.md](DOCKER.md).

`nebula-server` is Nebula without a window: the same engine as the desktop and Android apps, with the interface in the browser and the Newznab and SABnzbd APIs on the same port. It's meant for a server, a NAS or a container, next to Sonarr and Radarr.

```
nebula-server --data-dir ~/.config/nebula --port 5080
```

The first time, it prints a link to create your user:

```
First start. To create your user, open http://localhost:5080/#setup=K7QMZ-4XTRP (replace localhost with this machine's address if you open it from another one). Code: K7QMZ-4XTRP
```

Open it and choose a user name and a password (8 characters at least). The code proves that the server is yours: without it, the first one on the network to open the page could keep it. After that the first-run wizard is the same as in the app: pick your features and add your servers and indexers.

Nebula also works from outside your home, but not by opening the port as it is: see [HTTPS.md](HTTPS.md).

## Options

Every option can also be given as an environment variable, which is handier in Docker and systemd.

| Option | Variable | Default | What it does |
|---|---|---|---|
| `--data-dir` | `NEBULA_DATA_DIR` | `/config` in Docker, `~/.config/nebula` elsewhere (`%APPDATA%\Nebula Server` on Windows) | Settings, queue, history, logs, `auth.json` and `secret.key`. |
| `--port` | `NEBULA_PORT` | `5080` | Port for the interface and the APIs. |
| `--bind` | `NEBULA_BIND` | `0.0.0.0` | Address to listen on. `::` adds IPv6, and `127.0.0.1` keeps it to this machine (behind a [reverse proxy](HTTPS.md), for example). |
| `--download-dir` | `NEBULA_DOWNLOAD_DIR` | `~/Downloads/Nebula` (`/downloads` in Docker) | Default download folder. It only counts until the settings are saved for the first time; after that, change it in **Settings → Downloads → Folders**. |
| `--frame-ancestors` | `NEBULA_FRAME_ANCESTORS` | `'self'` | Other sites that may show Nebula inside a frame, for [dashboards](HTTPS.md#inside-a-dashboard). |

`nebula-server --help` lists them, and `--version` prints the version. Two commands:

- `nebula-server setup-code` prints the code to create the user, while there isn't one. If the data folder isn't the default one, add `--data-dir`.
- `nebula-server healthcheck` exits with 0 if the server on that port answers `/health` (Docker uses it).

Only one Nebula can use a data folder. A second one with the same folder doesn't start and says so.

## What's different from the app

The interface is the same, minus what only makes sense with a window on your own computer:

- No window bar, tray, start with Windows, `.nzb` file association, clipboard watching, shutdown after finishing or built-in updater. Update the binary or the container image instead.
- Folders are picked with Nebula's own folder browser, which shows the **server's** folders, not the ones on the computer you're browsing from.
- `.nzb` files are uploaded from the browser: drag them onto the page or use **Add NZB**.
- Opening a finished download in a file manager isn't possible; History shows its path.
- On a narrow screen (a phone) the interface switches to the phone layout, with the floating tab bar.
- **Settings → Web account** shows who is signed in, signs out and changes the password.

## Signing in

`auth.json` in the data folder holds the user name, the password's argon2 hash, the key that signs the session cookies and the admin key. It's written with permissions `600`. A session lasts 30 days in each browser and survives restarts. **Sign out** ends that session on the server too, and changing the password ends all of them.

Each wrong password makes the next try from that address wait longer, up to 10 seconds.

Forgot the password? Stop Nebula, delete `auth.json` and start it again: it prints a new code to create the user again. Nothing else is lost, but the admin key changes too.

Scripts and the [`nebula` command line](CLI.md) can call the interface's commands without a cookie by sending the **admin key** in an `X-Api-Key` header. nebula-server creates it on first start, even before the web user exists, and **Settings → Web account** shows it and can replace it. It can do everything the interface can, including reading your passwords, so keep it to yourself.

The **API key** in **Settings → Apps and devices → API** is another one: it only works for the Newznab and SABnzbd APIs. That's the one for Sonarr, Radarr and Prowlarr, which send it in every request and keep it in download links. Up to 1.12 the same key opened everything; scripts that used it need the admin key now.

## Sonarr, Radarr and Prowlarr

The [Newznab](API.md) and [SABnzbd](SABNZBD.md) APIs answer on the same port as the interface, at `/api` and `/sabnzbd/api`, with the API key from **Settings → Apps and devices → API**. In nebula-server they're on from the start, and **Enable API** there turns them off. In Sonarr or Radarr add a **SABnzbd** download client with the server's host, port `5080`, an empty URL Base (or `/sabnzbd`) and that key. **Settings → Apps and devices → API** shows the exact values.

Up to 1.13.2, turning on **Enable API** also opened port `5077`, the one of the desktop app. nebula-server doesn't open it anymore: if a program was using it, change its port to `5080`.

## Control from the phone

The [Android app](REMOTE.md) can control a nebula-server like any other Nebula: turn on **Settings → Apps and devices → Remote control**. It uses its own port, TCP `5078`, and UDP `5078` so that the phone finds the server. Or open the server's address in the phone's browser: it's the same interface.

## par2 and 7-Zip

Repair and extraction use the system's `par2` and `7zz`/`7z`/`7za`, found in `PATH` (or in `<data-dir>/tools`). For speed, [par2cmdline-turbo](https://github.com/animetosho/par2cmdline-turbo) is recommended. On Debian/Ubuntu:

```
sudo apt install par2 7zip
```

If one is missing, **Settings → Post-processing** says so and lets you type the full path of each program; leave the field empty to find it automatically. Without par2 or 7-Zip, a download that needs them fails and keeps what it downloaded: install the program and press **Retry** in History.

## Passwords and API keys

On Linux and macOS, passwords and API keys in `config.json` are encrypted with ChaCha20-Poly1305. The key is `secret.key` in the data folder, created with permissions `600` the first time something is encrypted. Keep it with `config.json` when you move or back up the data folder: without it the passwords have to be typed again. The addresses of the RSS feeds and the fallback passwords are encrypted too. Settings written by an older version are still read and get encrypted the next time they are saved.

If the key can't be created or read, Nebula says so and doesn't save the passwords, instead of saving them in the clear.

## If a file is damaged

The settings (`config.json`), the web user (`auth.json`) and the paired phones (`remote.json`) are saved so that a power cut leaves the old version or the new one, never half of it, and the previous version is kept in a `.bak` next to each one. If a file can't be read, Nebula restores it from the copy, says so in the log and keeps the damaged one as `<name>.damaged-<date>`.

If there is no usable copy, nebula-server doesn't start and says why. Starting from scratch would overwrite your settings, and without `auth.json` anyone on the network could create the user. Restore the file from a backup, or delete it to start over.

## Stopping

`Ctrl+C`, `docker stop` and `systemctl stop` (SIGINT or SIGTERM) stop Nebula cleanly: it stops accepting connections, gives open browser tabs up to 3 seconds, saves the queue and the history and exits. Downloads in progress continue where they were on the next start.

## The HTTP interface

What the browser uses, also useful for scripts:

| Route | What it is |
|---|---|
| `GET /health` | `{"status": "ok", "version": "…"}`, without signing in. For Docker's healthcheck and monitors. |
| `GET /api/v1/auth` | `{needsSetup, user, minPassword, version}` and, signed in, `eventsToken`. |
| `POST /api/v1/auth/setup` | `{username, password, code}`. Creates the user (only the first time, with the code the server prints) and signs in. |
| `POST /api/v1/auth/login` | `{username, password}`. Sets the session cookie. |
| `POST /api/v1/auth/logout` | Ends the session. |
| `POST /api/v1/invoke/<command>` | The interface's commands, with the same names and arguments (camelCase JSON) as in the app: `get_queue`, `pause_job` `{"id": …}`, `set_speed_limit` `{"kbps": …}`… `import_nzb` takes the raw `.nzb` as the body and its name in an `X-Name` header. Errors come as `{"error": "…"}`. |
| `GET /api/v1/events` | WebSocket with every engine event as `{"event": "<name>", "payload": …}` (see [ARCHITECTURE.md](ARCHITECTURE.md#the-event-bus)). With the cookie it also needs `?token=<eventsToken>`; with the admin key it doesn't. |
| `GET /api/v1/events/sse` | The same events as Server-Sent Events. |
| `/api`, `/sabnzbd/api`, `/newznab/api` | The Newznab and SABnzbd APIs. |

Everything under `/api/v1/` except `/api/v1/auth*` needs the session cookie or the admin key in `X-Api-Key`. With the cookie, a `POST` also has to be `Content-Type: application/json` or carry `X-Name`, which another website can't send. Scripts should use the admin key:

```bash
curl -H "X-Api-Key: $KEY" -H "Content-Type: application/json" -d '{"kbps": 5000}' \
  http://nas:5080/api/v1/invoke/set_speed_limit
```

Request bodies are limited to 100 MB, and the server takes 256 connections at a time.

## Installing as a service (systemd)

The [Release](../../../releases) has `nebula-server_<version>_linux_x64` and `_linux_arm64`: one static binary that runs on any Linux distribution. [`deploy/nebula-server.service`](../deploy/nebula-server.service) runs it as its own `nebula` user with its data in `/var/lib/nebula`; the steps to install it are at the top of the file. The code to create your user is in `journalctl -u nebula-server`.

As it is, the service **can only write in `/var/lib/nebula`**. To download somewhere else, run `sudo systemctl edit nebula-server` and add the folder:

```ini
[Service]
ReadWritePaths=/mnt/media/downloads
```

Then give it to the `nebula` user (`sudo chown nebula: /mnt/media/downloads`), restart the service and choose the folder in **Settings → Downloads → Folders**. Folders inside `/home` also need `ProtectHome=no`.

To update it, see [UPDATING.md](UPDATING.md#nebula-server-without-docker).

## Building

```
npm ci && npm run build          # the interface, into dist/
cargo build --release -p nebula-server
```

The interface in `dist/` goes inside the binary (`target/release/nebula-server`), so it's a single file. In a debug build it's read from `dist/` on every request, so `npm run build` is enough to see interface changes.
