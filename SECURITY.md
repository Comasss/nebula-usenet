# Security

## Reporting a problem

Please don't open a public issue. Use **[Report a vulnerability](https://github.com/Comasss/nebula-usenet/security/advisories/new)** in the repository's Security tab: only the maintainer sees it. If that button isn't there, open an issue that just asks for a private way to get in touch, without details. Include the version, the system, what happens and how to repeat it.

Only the latest version gets fixes.

## What Nebula trusts and what it doesn't

Useful for deciding how to install it, and for judging whether something is a vulnerability.

- **An NZB, a PAR2, an archive, an RSS feed, or the answer of an indexer or a news server can come from anyone.** None of them should be able to write outside the download folder, run anything or stop Nebula. par2cmdline-turbo and 7-Zip read the downloaded files as separate programs.
- **Whoever signs in to nebula-server, or has the admin key, controls Nebula completely.** They can read the passwords stored in it and choose scripts to run, with the permissions of the user it runs as. Give it its own user, and don't publish it on the internet without [HTTPS](docs/HTTPS.md).
- **The API key for Sonarr and Radarr** only works for the Newznab and SABnzbd APIs: searching, adding, following and removing downloads.
- **A paired phone** can manage the downloads, never the settings ([details](docs/REMOTE.md#what-a-paired-phone-can-do-and-see)).
- **Passwords and API keys** are stored encrypted: with DPAPI on Windows, and with a key in the system's keyring on Linux and macOS. nebula-server keeps the key in `secret.key`, next to the settings, so someone who can read the whole folder can read the passwords. On Android they're in the app's private folder.
- **Updates** are checked against the Release's checksums and, if the versions are signed, against a key that the app already has, not one that comes with the update ([how](docs/RELEASING.md)).
