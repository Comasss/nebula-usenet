# Troubleshooting

The first thing to look at is the **Log** (on a phone, **Settings → Log**): almost everything that goes wrong is there with its reason. To report a problem, open an [issue](../../../issues) with the version, the system and the lines of the log around it. Check that they don't contain anything private.

## Where things are

| | Settings, queue, history and log |
|---|---|
| Windows | `%APPDATA%\Nebula` |
| Linux | `~/.config/Nebula` |
| macOS | `~/Library/Application Support/Nebula` |
| nebula-server | `~/.config/nebula`, `/config` in Docker, `/var/lib/nebula` with the systemd service |

The log is `logs/nebula.log` in that folder. At 5 MB it becomes `nebula.old.log` and a new one starts. In Docker, `docker logs nebula` shows it too.

## Downloads

**The server says the user or password is wrong.** Copy them again from the provider's page, not from the e-mail: many use a user name that isn't the e-mail address. Nebula tries again after 1, 5, 15 and 30 minutes; saving the server tries at once.

**“Too many connections”.** Your plan allows fewer than the number in the server's settings, or another program or device is using them. Lower the number. Nebula adapts in the meantime.

**It's slow.** Look at the state of the server in **Servers**.
- With all connections active, the limit is the provider, your line or the disk. Try **Articles per request** at 4 if the server is far away ([why](DOWNLOADING.md#articles-per-request)).
- If the speed goes up and down, the disk may be the limit, typically a NAS or a USB drive. Put the [temporary folder](DOWNLOADING.md) on another disk.
- Check that there's no speed limit in **Settings → Downloads → Queue and speed**, or a task that sets one.

**“Missing articles” or “recovery blocks”.** The post is incomplete on your servers: it's old, or it was taken down. Another backup server from a different provider network may have what's missing. If what you got is still useful (a video with a few seconds broken), press **Keep what was downloaded** in History.

**It failed, and now?** **Retry** only asks for what's missing. If it failed while extracting because of the password, **Retry extraction** lets you type it.

**“No space left”.** Nebula stops the queue. Make room and resume it. While it works, a download needs up to twice its size: the archives and what comes out of them.

## Sonarr and Radarr

**The test fails.** The host has to be the one Sonarr sees: in Docker, the name of the service (`nebula`) or the server's IP, not `localhost`. The port is `5080` with nebula-server and `5077` with the desktop app, where you also have to turn on **Allow connections from the local network**. The key is the one in **Settings → Apps and devices → API**, not the admin key.

**It downloads, but doesn't import.** Sonarr looks for the files in the path Nebula reports. In Docker, both containers need the same folder mounted at the same place ([an example](DOCKER.md#with-sonarr-and-radarr-compose)). If that isn't possible, add a **Remote Path Mapping** in Sonarr.

**Downloads go to the wrong folder.** The category in Sonarr has to exist in Nebula with the same name (**Settings → Downloads → Categories**).

## nebula-server

**I can't create the user: it asks for a code.** It's in what the server prints when it starts: `docker logs nebula`, or `journalctl -u nebula-server`. `nebula-server setup-code` prints it again ([more](SERVER.md#signing-in)).

**I forgot the password.** Stop Nebula, delete `auth.json` in the data folder and start it again. Only the user and the admin key are lost.

**It doesn't start and says a file is damaged.** [What to do](SERVER.md#if-a-file-is-damaged).

**“There's already another Nebula running with the data folder”.** Two programs with the same folder would overwrite each other's queue. Close the other one, or give each one its own with `--data-dir`.

**The interface doesn't update by itself behind a proxy.** The proxy isn't passing WebSocket: see [HTTPS.md](HTTPS.md).

**It can't write to a folder.** In Docker, `PUID` and `PGID` have to be the owner's (`ls -ln` on the host shows the numbers). With systemd, the folder also has to be in `ReadWritePaths` ([how](SERVER.md#installing-as-a-service-systemd)).

## The desktop app

**It doesn't open on Windows.** It needs WebView2. The installer adds it; with the portable `.exe`, get it from [Microsoft](https://developer.microsoft.com/microsoft-edge/webview2/).

**macOS says it can't be opened.** [The first time needs an extra step](DESKTOP.md#installing).

**The AppImage doesn't open.** On Ubuntu 24.04 and later, install `libfuse2t64`.

**The passwords have disappeared.** The key to read them is in the system's keyring. If it was locked when Nebula started, unlock it and open Nebula again: they come back. After reinstalling the system or changing user, they have to be typed again.

**The computer goes to sleep in the middle of a download.** **Settings → General → Keep the computer awake while downloading** has to be on. Closing a laptop's lid still puts it to sleep.

## On the phone

See [ANDROID.md](ANDROID.md#downloading-in-the-background) if downloads stop, and [REMOTE.md](REMOTE.md) if it doesn't find the computer.
