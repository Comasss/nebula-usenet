# The `nebula` command line

`nebula` controls a [nebula-server](SERVER.md) from the terminal: add NZBs, look at the queue and the history, pause, remove, limit the speed and search your indexers. `nebula get` also downloads an NZB on its own, without any server running, which is handy in scripts.

It comes in the Docker image (`docker exec nebula nebula status`) and in the [Release](../../../releases) as `nebula_<version>_linux_x64` and `_linux_arm64` (a static binary; rename it to `nebula` and put it in your `PATH`). On a computer that also has the desktop app, call it `nebula-cli` instead: on Linux the app's own program is `nebula` too. Building it yourself gives `nebula-cli` (`nebula-cli.exe` on Windows):

```bash
cargo build --release -p nebula-cli    # target/release/nebula-cli
```

## Connecting to the server

The commands that talk to a server need its address and its admin key (**Settings → Web account**; the API key for Sonarr and Radarr doesn't work here). The first value found wins:

1. `--url` and `--api-key`, or the variables `NEBULA_URL` and `NEBULA_API_KEY`.
2. `cli.toml` in the configuration folder (`~/.config/nebula/cli.toml`; `%APPDATA%\nebula\cli.toml` on Windows):

   ```toml
   url = "http://nas:5080"
   api_key = "the admin key"
   ```

3. Without a key, the one of a nebula-server on the same machine, read from its `auth.json`: `NEBULA_DATA_DIR`, `/config` (Docker) or `~/.config/nebula`. That's why `docker exec nebula nebula …` works with no setup. The address defaults to `http://localhost:5080` (or the port in `NEBULA_PORT`).

nebula-server creates the admin key on first start, before there is a web user. Up to 1.12 the command line used the API key; if you had it in `cli.toml` or `NEBULA_API_KEY`, replace it with the admin key.

## Commands

| Command | What it does |
|---|---|
| `nebula add <file.nzb or URL>… [--cat tv] [--priority high] [--via nntp] [--name N] [--paused] [--force]` | Adds to the queue. `--force` adds it even if it looks like a [duplicate](DOWNLOADING.md#duplicate-downloads). Priority: `low`, `normal`, `high`, `force`. `--via`: `nntp`, `debrid`, or the name or id of a server or debrid service; an unknown one is an error. A category Nebula doesn't have goes to Default, with a warning. |
| `nebula queue` | The queue: position, short id, status, priority, progress, size, speed, time left, category and name. |
| `nebula history [-n 20] [--failed]` | The latest history entries (dates in UTC), with the error of the failed ones. |
| `nebula pause [ID]`, `nebula resume [ID]` | The whole queue, or one download. |
| `nebula rm <ID>… [--delete-files]` | Removes from the queue or from the history. |
| `nebula speed [LIMIT]` | Shows or sets the limit: `10` (MB/s), `2.5M`, `500K`, `1G`, `0` or `off`. |
| `nebula search <words>… [-i indexer] [--newznab 5000] [-n 25] [--grab N] [--cat C]` | Searches every enabled indexer (or the ones given) and lists the newest first. `--grab N` adds result number `N` of the list you just saw: for an hour, the same search isn't sent to the indexers again. Its category comes from its Newznab category unless `--cat` is given. |
| `nebula status` | Version, speed, queue, limit, free space, servers and missing tools. |
| `nebula import <file> [--dry-run] [--replace]` | Imports servers, categories, folders, options and scheduled tasks from `sabnzbd.ini` or `nzbget.conf`, keeping what you have already changed in Nebula unless `--replace` is given. With `--dry-run` it only shows them. See [IMPORT.md](IMPORT.md). |
| `nebula tui` | The queue in the terminal, updated every second: arrows to choose, `p` pause/resume, space pause everything, `d` twice remove, `q` quit. |
| `nebula completions <shell>` | Completion script for `bash`, `zsh`, `fish`, `powershell` or `elvish`. |
| `nebula get <file.nzb> -o <folder>` | Downloads without a server (below). |

`ID` is a download's position in `nebula queue` (`1`, `2`…), its id or the start of its id, at least 4 characters (`5df4`). A short number is always a position, so `nebula rm 3` can't match an id that starts with 3. History entries go by id.

Every command accepts `--json` and then prints JSON instead of text: the same data the web interface gets (`queue`, `history`, `search`), or a short object (`{"added": [...]}`, `{"removed": [...]}`, `{"speedLimitKbps": 0}`…).

```bash
# Add every NZB in a folder to "movies"
nebula add ~/Downloads/*.nzb --cat movies

# Pause downloads at 8:00 and resume at 23:00 (crontab)
0 8 * * *  nebula pause
0 23 * * * nebula resume

# Name of what is downloading now
nebula queue --json | jq -r '.jobs[] | select(.status == "downloading") | .name'
```

## `nebula get`: downloading without a server

```bash
nebula get release.nzb -o ~/Downloads --server nntps://user@news.example.com:563?conns=20
```

It starts the engine inside the command, downloads the NZB into `<folder>/<name>`, verifies, repairs and extracts it, shows a progress bar and exits when it's done.

**If it stops halfway**, because of Ctrl+C, a lost connection, a full disk or a wrong archive password, run the same command again: it goes on from there. Until then, what it needs is in a hidden folder next to the download, `.nebula-get-…`, with its log; when the download finishes, nothing stays behind except the download. `--fresh` starts over instead.

- `--server` (repeatable; the first one is the main one, the rest are backups): `nntps://` with TLS (port 563 by default) or `nntp://` without it (119). In the query: `conns=` connections, `pipeline=` articles per request (2 by default), `verify=0` to accept any certificate, `name=`. Escape `@` and `:` in the user name or password as `%40` and `%3A`.
- The password of the server is asked for if the address doesn't have it. In scripts, put it in `NEBULA_SERVER_PASSWORD`, or the whole address in `NEBULA_SERVER` (several, separated by spaces): anything written in the command itself can be seen by the other users of the machine in the list of processes.
- Without `--server`, the servers of the Nebula on this machine are used (the desktop app or nebula-server, from the same folders as above). The desktop app keeps the key to its passwords in the system keychain: macOS asks for permission, and Linux needs `secret-tool` (package `libsecret-tools`).
- `--password` for the archives (or `NEBULA_ARCHIVE_PASSWORD`), `--timeout` to give up after that many seconds without receiving anything (120 by default, 0 never), `--verbose` to print the log, `--json` for a summary in JSON at the end.
- `--no-pp` doesn't verify, repair or extract. The files are put in the folder even if articles are missing, and then the exit code is `3`.
- par2 and 7-Zip are the ones set in that Nebula's settings, the desktop app's, or the system's (`PATH`). If one is missing and this NZB needs it, the command says so before downloading anything.

### Exit codes

| Code | Meaning |
|---|---|
| `0` | Completed (warnings, if any, go to stderr). |
| `1` | Error: no servers, can't read the NZB, par2 or 7-Zip missing, no space left, can't reach nebula-server, wrong admin key… |
| `2` | Wrong usage: unknown option, bad priority or speed, ambiguous id, unknown `--via`. |
| `3` | The download failed: articles missing from every server, wrong user or password, or nothing received for `--timeout` seconds. |
| `4` | Verification or repair failed (not enough PAR2 blocks). |
| `5` | Extraction failed (wrong password, damaged archive…). |
| `130`, `143` | Stopped with Ctrl+C, or with `kill` (a container that stops). The same command goes on from there. |

The other commands exit with `0`, `1` or `2`.

## Language

Messages follow the system language (`LANG`/`LC_ALL`, or Windows' display language), in the same 12 languages as the app; `--help` is in English.
