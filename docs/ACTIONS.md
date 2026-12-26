# Actions on finish

Nebula can do something when a download **completes**, when one **fails** or when the **queue becomes empty** (nothing waiting or paused left). They're in **Settings → Post-processing → On finish**. Each action chooses which of the three cases trigger it, and **Test** runs it on the spot.

| Action | What it needs |
|---|---|
| Discord | The channel's webhook URL. |
| Telegram | The bot's token and the chat id. |
| ntfy | Server, topic and, if it needs one, an access token. |
| Webhook | Any URL. It receives a `POST` with JSON (below). |
| Script or program | Its path and a time limit. Not on Android. |
| Shut down, sleep or hibernate | Only with the queue empty. Not on Android or nebula-server. |

Actions never hold up the downloads. A notification that can't be sent because there's no connection, or because the service is down or asks to wait, is repeated a few times. If it still doesn't get through, the reason is in the Log. Tokens and webhook addresses are stored encrypted.

## Scripts

The script gets these environment variables:

| Variable | What it is |
|---|---|
| `NEBULA_EVENT`, `NEBULA_STATUS` | `completed`, `failed` or `queueEmpty` |
| `NEBULA_NAME` | Name of the download |
| `NEBULA_PATH` | Where it ended up |
| `NEBULA_SIZE` | Size in bytes |
| `NEBULA_ERROR` | The reason, if it failed |
| `NEBULA_STAGE` | The stage that failed (`download`, `repair`, `extract` or `move`) |

`.ps1` files run through PowerShell. Past the time limit, Nebula stops the script and everything it started.

```bash
#!/bin/sh
# Leave a line for every finished download
echo "$(date) $NEBULA_STATUS $NEBULA_NAME → $NEBULA_PATH" >> ~/nebula.txt
```

On Linux and macOS the file has to be executable (`chmod +x`). In nebula-server, scripts run as the user of the service, and in Docker, inside the container.

## Webhooks

```json
{
  "event": "completed",
  "name": "Some.Show.S01E01.1080p",
  "status": "completed",
  "path": "/downloads/tv/Some.Show.S01E01.1080p",
  "size": 2147483648,
  "durationSecs": 95,
  "avgSpeed": 22605091,
  "via": "News server",
  "error": null,
  "stage": "",
  "completed": 1,
  "failed": 0,
  "title": "✅ Download completed",
  "message": "Some.Show.S01E01.1080p · 2.0 GB",
  "app": "Nebula",
  "version": "1.13.3"
}
```

`avgSpeed` is in bytes per second. With `queueEmpty`, `completed` and `failed` count the downloads since the last time the queue was empty.

## Shutting down

When the queue empties, Nebula first waits for the scripts and notifications in progress and then counts down 60 seconds. You can cancel in the window, the notification or the tray menu. It waits for everything in the queue, also what is paused.

**Just this once** is also in the speed panel of Downloads and in the tray menu: it's used up when it triggers.
