# Download options

Options that decide how Nebula downloads and post-processes, beyond servers and categories. They are the same in the desktop and Android apps, in nebula-server and in Docker.

| Option | Where | Default |
|---|---|---|
| [Check before downloading](#check-before-downloading) | Settings → Downloads → Queue and speed → Advanced | Off |
| [Duplicate downloads](#duplicate-downloads) | Settings → Downloads → Queue and speed | Add and warn |
| [Deobfuscate file names](#deobfuscate-file-names) | Settings → Post-processing → Advanced | On |
| [Extract while downloading](#extract-while-downloading) | Settings → Post-processing → Advanced | Off |
| [Fallback passwords](#fallback-passwords) | Settings → Post-processing | None |
| [Unwanted files](#unwanted-files) | Settings → Post-processing | Warn, with `exe scr com bat cmd lnk vbs msi ps1 jar` |
| [Scheduler](#scheduler) | Settings → Downloads → Queue and speed | No tasks |
| [Download quota](#download-quota-per-server) | Servers → edit a server | No quota |
| [Articles per request](#articles-per-request) | Servers → edit a server | 2 |
| [Optional server](#when-a-server-doesnt-answer) | Servers → edit a server | Off |
| [Keep the computer awake](#keeping-the-computer-awake) | Settings → General | On |

## What “completed” means

A download only goes to History as completed when Nebula knows it's right:

- With PAR2, every set in the NZB is verified and repaired, whatever its files are called.
- Without PAR2, no article is missing and each one matches its checksum, or the archive extracted without errors.
- A missing `.nfo`, a sample or something as small only leaves a warning.

If something can't be repaired it goes to History as **failed**, and what was downloaded is kept:

| | |
|---|---|
| **Retry** | Asks only for what's missing. |
| **Retry extraction** | If it failed there, with another password if you want. Nothing is downloaded. |
| **Keep what was downloaded** | Extracts whatever can be extracted and moves it to the destination, even if it's incomplete. |

Removing the entry from History deletes its temporary files.

Archives are extracted in a temporary folder and everything goes to the destination at once, so a half-extracted video never shows up there. Nothing of yours is replaced: if the name is taken, the new one gets a number. If Nebula closes or the disk fills up while moving, it goes on from there.

## Check before downloading

Before downloading anything, Nebula asks the server about every article with `STAT`, which only checks that it exists. It uses the same connections as the download, so it doesn't need extra connections from your provider. If an article is missing from the main server, the backup servers are asked, in priority order.

- As soon as more is missing than the PAR2 recovery files can repair (or something is missing and there are no PAR2 files), the download is canceled and goes to History as failed with the reason. **Nothing has been downloaded** by then.
- If it can be completed, the download starts. Articles that the check already knows are missing are not requested again, and articles missing only from the main server go straight to a backup server.
- While it checks, the download shows **Checking** with its own progress. Sonarr and Radarr see the SABnzbd status `Checking`.

It takes a moment at the start (a few seconds for a typical episode), so it's off by default. It's most useful with old posts, blocks that are often taken down, or a metered connection. Without it, **Cancel hopeless downloads** still stops a download midway when it can no longer be repaired.

## Duplicate downloads

A new NZB counts as a duplicate when a download with the same name (ignoring case, dots, dashes and spaces) or the same NZB content (the first article of each file, even from a different indexer) is in the queue or in History as completed. Failed downloads don't count, so you can retry them.

| Option | What happens |
|---|---|
| Add anyway | Nothing, as before. |
| Add and warn | It's added with a warning on the download and in the log. |
| Add paused | It's added paused, with the warning. |
| Don't add | It's rejected with "Already queued or downloaded". Sonarr and Radarr get the error through the SABnzbd API. |

`nebula add --force` adds it whatever this option says.

## Deobfuscate file names

Many posts use random names (`a8f3c1….mkv`, or no extension at all) so that they are harder to take down. Nebula fixes them in three steps:

1. While downloading, a file takes the name in its yEnc header when it's better than the NZB's.
2. Before verifying, the `.par2` file is read. It lists every file's real name, size and the MD5 of its first 16 KB, so files that match get their real name back.
3. At the end, if the largest file still has a random name and is clearly the main file (at least twice the size of the next one), it takes the download's name, and so do its companions with the same name (`.srt`, `.nfo`…). Season packs with several similar files are left alone.

## Extract while downloading

Each archive (RAR, 7z, ZIP or split volumes) is extracted as soon as all of its volumes are downloaded without errors, while the rest of the download continues. Season packs and other downloads with several archives finish sooner. The cost is extra disk and CPU work during the download.

- One archive is extracted at a time. If one fails (a missing volume, a wrong password), it's tried again at the end as usual.
- If the PAR2 check then has to repair anything, every archive is extracted again at the end, so a damaged file never stays.
- It needs **Extract archives** on. Off by default.

7-Zip only extracts an archive once all its volumes are there, so a download with a single archive gains nothing.

## Fallback passwords

If an archive is protected and the download's password (from the NZB, the `{{password}}` in the name or the one you typed) doesn't open it, Nebula tries these passwords in order. The log says when a fallback password worked. If none works, the download fails with "Wrong password" and you can retry the extraction from History with another one. They're stored encrypted.

## Unwanted files

Files with these extensions are checked twice: in the NZB when it's added, and among the extracted files at the end. Type them without the dot; **Restore** brings back the default list.

| Action | In the NZB | After extracting |
|---|---|---|
| Do nothing | — | — |
| Warn | The download gets a warning. | History shows a warning. |
| Discard them | Those files aren't downloaded. | They are deleted. |
| Reject the download | It isn't added ("Contains unwanted files"). | The download fails. |

## Scheduler

Tasks that pause the queue, resume it or change the speed limit at a time of day, on the days you mark (none marked means every day). They use the local time of the machine that runs Nebula. In Docker that's the `TZ` variable (for example `TZ=Europe/Madrid`); without it, UTC.

- The tasks are checked every minute, so a task at 08:00 runs between 08:00:00 and 08:00:59.
- On start, Nebula applies what the latest tasks of the past week left behind. If the queue should be paused since 08:00 and Nebula starts at 10:00, it starts paused.
- You can still pause, resume or change the limit by hand; the next task changes it again.
- A speed limit of 0 removes the limit.

## Download quota per server

Some providers sell blocks of data or limit how much you can download. Each server can have a quota in GB and when it resets: every day, every week (on the weekday you choose), every month (on day 1–28) or never.

- What each server downloads is counted and saved in `quota.json` in the data folder, so it survives restarts.
- When a server reaches its quota, it stops being used until the next period. Downloads go on with the other servers; if there are none left, they wait.
- **Servers** shows how much of the quota is used, the **Quota used up** state and a **Reset** button that sets the count back to zero.
- Periods start at 00:00 local time on the day they reset.

## Articles per request

Without pipelining, a connection asks for an article, waits for it and asks for the next one. The time the request takes to reach the server and come back is lost on every article, and the farther the server, the more is lost. With **Articles per request** each connection has the next ones already asked for (NNTP pipelining, as in SABnzbd 5).

Measured with `dev/nntp-bench` and 750 KB articles, 40 ms away and 8 connections: 133 MB/s one at a time, 189 MB/s with 2 and 328 MB/s with 4. If your line is already full, nothing changes: try more only if the download doesn't reach your speed with a distant server, or before adding connections.

- 1 turns it off. The maximum is 20.
- The [check before downloading](#check-before-downloading) also uses it, with 8 times as many requests in a row, because they are one line each.
- Nebula checks that every answer is for the article it asked for. If a server skips requests, or doesn't say which article it is sending, Nebula goes back to one at a time with that server and says so in the log.

## Connections

Nebula opens one connection and, once the server lets it in, the rest. A wrong password is then a single failed login, not one per connection, which some providers answer by locking the account.

- **Too many connections**: Nebula keeps the ones the server accepts and tries one more after 30 seconds, then less and less often, until it's back at the number you set. If none gets in (another device is using them all), it tries again after a few seconds and, if that goes on, uses the backup servers.
- **Rejected login**: it's tried again after 1, 5, 15 and 30 minutes, in case it was a passing problem of the provider. Saving the server tries at once.
- **Changing a server**: the old connections are closed before opening new ones, so together they never go over your account's limit. What was on its way is asked for again, and a new server is also asked for the articles that were already given up.

## When a server doesn't answer

Not answering isn't the same as not having the article. If a server goes down in the middle of a download, the others take over, and the articles that only that server could have wait up to 10 minutes for it. Before giving them up, Nebula asks it again.

For a block account or a server you use now and then, turn on **Optional: if it doesn't respond, don't wait for it** when editing it.

## Keeping the computer awake

While something is downloading, repairing or extracting, the computer doesn't go to sleep by itself (the screen can still turn off). It doesn't count what is paused, or waiting for a server or a quota. It's in **Settings → General** and only exists in the desktop app. Closing a laptop's lid still puts it to sleep.
