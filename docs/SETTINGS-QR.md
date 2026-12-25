# Moving your settings to another device

Servers, indexers, debrid services, RSS feeds and rules, categories, actions and preferences can go from one Nebula to another with a QR code. What you already have on the other device is updated, what's new is added and nothing is deleted. Folders, the history and the options of each system (tray, start with Windows, vibration…) stay as they are.

It's in **Settings → Apps and devices → Move to another device**.

| From → to | Steps |
|---|---|
| Computer → phone | On the computer, **Send my settings**. On the phone, **Scan QR code**. The phone gets the settings encrypted over your Wi-Fi. |
| Phone → computer | On the computer, **Receive settings**. On the phone, **Scan QR code**. The computer asks before importing. |
| Without a network in common | **Show the full QR code**: it carries the settings inside, so it's bigger and the camera has to be closer. Or **Copy code**, send it to yourself and **Paste code** on the other device. |

A few things to know:

- **The code includes your passwords and API keys.** Don't share it or leave it in a chat.
- The small QR code stops working after 10 minutes, after it's used, or after five wrong attempts.
- If the phone can't reach the computer, check that both are on the same Wi-Fi (not the guest one), without a VPN, and that the firewall lets Nebula through. The phone also asks the network for the computer, so a virtual adapter in the address isn't a problem.
- nebula-server in Docker doesn't offer the QR code to receive settings: the phone couldn't reach the address inside the container. Copy the code instead.
