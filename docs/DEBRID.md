# Debrid services (TorBox and Premiumize)

Instead of downloading from your Usenet server, Nebula can send the NZB to a debrid service. The service downloads it on its own servers and Nebula fetches the finished files over HTTPS. You don't need a Usenet provider for that, and it's often faster.

You need a **TorBox** account with the **Pro** plan, or a **Premiumize** premium account.

## Setting it up

1. **Debrid → Add service**. Paste the API key and press **Test API key**.
   - TorBox: torbox.app → Settings → API Key.
   - Premiumize: premiumize.me → Account → API Key.
2. **Settings → Downloads → NNTP / Debrid** decides what to use by default:
   - **NNTP**: your servers. You can still choose a debrid service for each NZB in the add window, for a [category](CATEGORIES.md) or for an [RSS rule](RSS.md).
   - **Debrid**: the first service in the list. If it fails, the next one is tried and, if you allow it, NNTP as a last resort. A service you chose yourself for a download isn't swapped for another one.

Without NNTP servers, debrid is used automatically.

## What a download goes through

| Stage | What happens |
|---|---|
| Sending the NZB | One at a time for each service, in the order of the queue. If the service already has the files, they're ready at once (⚡ in the add window, with TorBox). |
| Downloading on the service | Nebula shows its progress and speed. |
| Downloading to this device | Several connections with 32 MB pieces, which go on where they were after closing Nebula. |
| Verifying and extracting | As with NNTP, if there's something left to do. The files are the same, never packed in a `.zip`. |

## Limits and waits

- **TorBox accepts 60 NZBs per hour.** Nebula sends 55 at most and says so in the download. The rest wait for their turn.
- When a service asks to wait, every download of that service waits, instead of each one insisting.
- **No connection**: it waits, as with NNTP.
- **The service answers, but doesn't work**: after an hour, Nebula goes on to the next method if there is one. If there's none, it keeps trying for 12 hours.
- **The API key is rejected**: the downloads are paused, not failed. Fix the key and resume them.
- If the service loses a download halfway, Nebula sends the NZB again and only fetches the files it didn't have.

## What is deleted from your account

With **Delete from the service when done** (on by default), Nebula deletes from the service what it sent there itself, and nothing else:

- In Premiumize, each download goes into a folder created just for it, with its name and a code in brackets (`Some.Show.S01E01 [3f9c2a7e]`). That folder is what's deleted.
- In TorBox, it deletes the download itself. Removing a download from Nebula's queue takes it out of TorBox's too.

## Trying it without an account

`dev/mock_nntp.py` simulates both services. See [CONTRIBUTING.md](../CONTRIBUTING.md#without-real-accounts).
