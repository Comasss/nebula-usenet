# Controlling Nebula from your phone

The Android app can show and manage the downloads of a Nebula that runs somewhere else: the desktop app on Windows, Linux or macOS, or a [nebula-server](SERVER.md). Everything goes directly between the phone and that computer. There's no account, no cloud server and no port to open on your router.

For a nebula-server there's another way: open its address in the phone's browser, which shows the same phone layout.

## At home (same Wi-Fi)

1. On the computer, open **Settings → Apps and devices → Remote control** and turn on **Remote control** (it's off by default).
2. On Windows, **the first time, the firewall asks whether Nebula may use the network.** Allow it on **private networks**. If you dismissed the prompt, allow Nebula in *Windows Security → Firewall & network protection → Allow an app through firewall*. Your Wi-Fi must be set as a *private* network in Windows.
3. On the phone, open **Settings → Apps and devices → Control a PC**. On Android 17 or later, allow Nebula to reach nearby devices when it asks. Nebula searches the network and lists the computers it finds. Tap **Pair**.
4. The computer shows a window with the phone's name and a 6-digit code. If the phone shows the same one, press **Accept** on the computer and then **It's the same** on the phone. Both devices keep a key, so this only happens once. Pairing needs Nebula 1.13 or later on both.
5. Tap **Control**. Downloads, History and Statistics now show the computer's, with a bar on top saying **Controlling &lt;name&gt;** and a **Back to phone** button.

While you control a computer, the add button and the link bar send NZBs to it. When you share an `.nzb` or a link to Nebula and you have a paired computer, Nebula asks where to download it. If the computer goes to sleep or is turned off, the bar says so and the phone keeps retrying; it reconnects by itself, also when the address changes on the same network.

If the computer doesn't show up in the list (some routers block broadcasts), type its address in **Add by hand**: the IP and port shown on the computer under **Settings → Apps and devices → Remote control**, for example `192.168.1.20:5078`.

The same screen on the computer lists the paired phones. **Revoke** disconnects a phone at once and makes it pair again before it can control the computer.

## Ports

| Port | What it's for |
|---|---|
| TCP `5078` (you can change it) | Pairing and commands. |
| UDP `5078` (always this one) | Lets the phone find the computer. Without it, add it by hand. |

In Docker they have to be published too, and the search only works with the host's network: see [DOCKER.md](DOCKER.md#remote-control-from-the-phone).

## Away from home

Use [Tailscale](https://tailscale.com), a free private network between your own devices. Nothing needs to be opened on your router and no server is involved: the phone talks straight to your computer through an encrypted tunnel.

1. Install Tailscale on the computer and on the phone and sign in on both **with the same account**.
2. On the computer, open Tailscale and note its IP, which starts with `100.` (for example `100.101.102.103`).
3. On the phone, with Tailscale connected, open Nebula → **Settings → Apps and devices → Control a PC** → **Add by hand** and type `100.101.102.103:5078`. Approve the code as at home.

From then on the phone reaches the computer wherever you are, as long as Tailscale is on both. Nebula remembers this address and the one at home, and tries both. If it doesn't connect, check that the firewall allows Nebula on the network type of the Tailscale adapter too.

## What a paired phone can do and see

It can add NZBs, pause, resume, move and delete downloads, change their priority and category, remove entries from the history and change the speed limit. It sees the queue, the history (with the folder where each download ended up) and the statistics, which name your servers, debrid services, indexers and categories.

It can't see or change the settings, and it never receives a password: not the ones of your servers and indexers, nor the ones of the archives.

## Security

- Pairing uses an X25519 key exchange, and both screens show a 6-digit code that comes out of it. The phone commits to its key before seeing the computer's, so a device in the middle can't try keys until the codes match: it gets one guess in a million.
- The code has to be confirmed on both sides. If you say it's different on the phone, the computer forgets the pairing too.
- After five pairings left unfinished within ten minutes, the computer stops accepting more for a while and tells you where they came from.
- After pairing, every message is encrypted and authenticated (ChaCha20-Poly1305, with a key derived from the one each device stored).
