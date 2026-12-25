# Updating Nebula

The settings, the queue and the history are kept when you update. What was downloading goes on where it was.

| | How |
|---|---|
| Windows, installer or portable `.exe` | Nebula tells you and installs it. |
| Linux, AppImage | Nebula tells you and replaces itself. |
| Android | Nebula tells you, downloads the APK and opens the Android installer. |
| Linux, `.deb` | Nebula tells you and opens the Release. `sudo apt install ./Nebula_<version>_linux_amd64.deb` |
| macOS | Nebula tells you and opens the Release. Replace the app in Applications. |
| Docker | [Pull the new image](#docker) |
| nebula-server | [Replace the binary](#nebula-server-without-docker) |
| `nebula` command line | [Replace the binary](#the-command-line) |

## The apps

Nebula looks for a new [Release](../../../releases) when it opens and every 6 hours. A window shows what's new: you can update, leave it for later or skip that version. **Settings → About** checks by hand, installs a skipped version and turns the automatic check off.

Before installing, Nebula compares the file with the checksum in the Release and, if the versions are [signed](RELEASING.md#signing-updates-recommended), with the signature. If something doesn't match, it doesn't install it.

## Docker

```bash
docker compose pull nebula && docker compose up -d nebula
```

Without Compose: `docker pull ghcr.io/comasss/nebula:latest`, then remove the container and create it again with the same options. Your data is in `/config`, not in the container.

To choose when to change version, use a fixed tag (`ghcr.io/comasss/nebula:v1.13.3`) instead of `latest`.

## nebula-server without Docker

```bash
v=1.13.3; arch=x64      # arm64 on ARM
cd /tmp
curl -fLO https://github.com/Comasss/nebula-usenet/releases/download/v$v/nebula-server_${v}_linux_$arch
curl -fLO https://github.com/Comasss/nebula-usenet/releases/download/v$v/SHA256SUMS.txt
sha256sum --check --ignore-missing SHA256SUMS.txt
sudo install -m755 nebula-server_${v}_linux_$arch /usr/local/bin/nebula-server
sudo systemctl restart nebula-server
```

Restarting saves the queue and goes on from there.

## The command line

The same steps with `nebula_${v}_linux_$arch`, installed as `/usr/local/bin/nebula`. It talks to any nebula-server from 1.13 on, but it's best to have the same version on both sides.

## Going back

Installing an older version over a newer one works, because old versions ignore what they don't know. Two things to take into account:

- **From 1.13.3 to an earlier one**: the addresses of your RSS feeds and the fallback passwords are now stored encrypted, and earlier versions can't read them. Type them again.
- **Make a copy of the data folder first** ([where it is](TROUBLESHOOTING.md#where-things-are)), with Nebula closed. In nebula-server, that includes `secret.key`.
