# Nebula on Android

The Android app is the same program as the desktop one: the same engine, with NNTP, PAR2 repair, extraction, indexers, debrid, statistics and 12 languages, and an interface designed for phones. It needs Android 7 or later on a 64-bit ARM device, which is practically all of them.

## Installing and updating

Download `Nebula_<version>_android_arm64.apk` from the [Release](../../../releases) on the phone, allow installing from that source and open it. From then on Nebula finds new versions by itself and opens the Android installer ([more about updates](UPDATING.md)).

## Downloading in the background

While something is downloading, repairing or extracting, Nebula keeps a notification visible. That's what tells Android not to stop it. You can switch to another app, turn the screen off or even remove Nebula from Recents: the download goes on, and when you open Nebula again it shows it where it is.

Some manufacturers close apps anyway to save battery. If downloads stop with the screen off, look for Nebula in the system's battery settings and set it to **Unrestricted**. [dontkillmyapp.com](https://dontkillmyapp.com) has the steps for each brand.

[RSS rules](RSS.md) and the [API](API.md) only work while Nebula is open or downloading.

## Adding NZBs

- The **+** button, for files on the phone.
- Opening a `.nzb` from a file manager or a browser.
- Sharing a file or a link to Nebula from another app.
- Copying a link: Nebula offers it when you come back, if **Watch the clipboard** is on.
- **Download** on a search result. Press and hold it to choose how to get it: all your NNTP servers, one of them, or a debrid service.

Press and hold a download or a history entry for its actions (pause, move, retry, remove…).

## Permissions

| Permission | What for |
|---|---|
| Notifications | The download notification, and the ones for finished downloads. |
| Access to all files | Only to save outside the default folder, `Download/Nebula`. Nebula suggests it when it opens: choose **Later** if you don't need it. It's also in **Settings → General → App and notifications**. |
| Nearby devices (Android 17 and later) | To reach other devices on your network: moving settings over the Wi-Fi, controlling a computer, Prowlarr or a server at home. Without it those connections simply get no answer. |
| Camera | To scan the QR code when [moving your settings](SETTINGS-QR.md). |
| Install apps | To install the new version when you update. |

Nebula's settings, which include your passwords, are left out of Google's backup. To take them to a new phone, use [the QR code](SETTINGS-QR.md).

## Controlling a computer

The same app can also show and manage the Nebula of your computer or server: see [REMOTE.md](REMOTE.md).
