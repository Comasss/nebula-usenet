# Publishing a version

`.github/workflows/build.yml` builds and tests every push. A push to `main` also publishes the version in `src-tauri/tauri.conf.json`, if it isn't published yet: the Release with its files and the Docker image. The apps then offer it to everyone.

On any other branch it does everything except publishing. It also opens the finished apps: on Windows, macOS and Linux, each one downloads, repairs and extracts an NZB from a simulated server, and the Android app does it in an emulator. The files and the notes of the Release are left in the `release` artifact of the run, ready to look at or to try on your own devices. The APK there is signed with the official key, so it installs over the published one.

## Steps

1. Bump the version. It has to be the same in `src-tauri/tauri.conf.json`, `Cargo.toml` (`[workspace.package]`) and `package.json`; the build stops if it isn't. Then update both lockfiles:

   ```bash
   npm version 1.14.0 --no-git-tag-version   # package.json and package-lock.json
   cargo update --workspace                  # Cargo.lock
   ```

2. Write what's new in `docs/releases/v1.14.0.md`. It goes at the top of the Release and in the update window of the app, which shows headings, lists and plain paragraphs, one per line.
3. Merge to `main` once the branch is green.

A published version never changes. Pushing to `main` again without a new number builds and tests, and publishes nothing. If something goes wrong halfway, nothing is visible yet: the Release only starts when every file is ready, and it's a draft until all of them are uploaded. Use **Re-run failed jobs** in the **Actions** tab, or push the fix. The same button finishes the version if the Release came out but the Docker image didn't.

GitHub can also enforce it: **Settings → General → Releases → Enable release immutability** locks the files and the tag of every new Release.

## Updating par2, 7-Zip and the actions

- The versions of par2cmdline-turbo and 7-Zip are in `dev/tools.sh`, with the commit of each tag. The Windows programs in `src-tauri/bin` come from their authors' releases and have to be replaced at the same time, along with their checksums and the versions in `NOTICE`; a test checks that everything matches.
- The actions in the workflows are pinned by commit, because a tag can be moved. Dependabot proposes the new versions in one pull request a month.
- `.github/workflows/audit.yml` looks for known vulnerabilities in the Rust and npm dependencies every week.

## Checking where a file came from

Every Release has `SHA256SUMS.txt`, and the build certifies each file with [GitHub's artifact attestations](https://docs.github.com/actions/security-for-github-actions/using-artifact-attestations). To check that a file was built by this repository, and from which commit:

```bash
gh attestation verify Nebula_1.13.0_x64-setup.exe --repo Comasss/nebula-usenet
```

## The Android key

The APK is signed with the key in the secrets `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS` and `ANDROID_KEY_PASSWORD`. Only the job that signs can read them, and it runs nothing else. Without them a version isn't published, and on the other branches the APK carries a debug key: good for trying it, but it doesn't install over the official one.

## Signing updates

The app never installs an update that doesn't match its checksum. The checksums are in the same Release as the files, though, so whoever managed to change one could change the other. That's why they're signed with a key that isn't in the Releases. The public half is in `src-tauri/update-key.pub` and goes inside the apps, which refuse a version without that signature. If the file is empty, versions aren't signed and the apps don't ask for it.

It takes five minutes, once:

1. Create the key on your computer, with OpenSSL 3:

   ```bash
   openssl genpkey -algorithm ed25519 -out nebula-update.pem
   ```

   On Windows, PowerShell can do it with nothing to install. It leaves the key on the clipboard:

   ```powershell
   $k = New-Object byte[] 32; [Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($k)
   "-----BEGIN PRIVATE KEY-----`n" + [Convert]::ToBase64String([byte[]]([Convert]::FromBase64String("MC4CAQAwBQYDK2VwBCIEIA==") + $k)) + "`n-----END PRIVATE KEY-----" | Set-Clipboard
   ```

2. In the repository, **Settings → Secrets and variables → Actions → New repository secret**: the name is `UPDATE_SIGNING_KEY` and the value, the whole key, with its BEGIN and END lines. Keep a copy somewhere safe outside the repository (a password manager is fine), and never paste it anywhere else.
3. Push anything to a branch. The first job, **Versión**, stops and says what the public half is: put it in `src-tauri/update-key.pub`.

From then on, every build checks that the two halves match before compiling anything. The first signed version installs over the previous ones as always, and the apps ask for the signature from the next one on.

**Don't lose the key or change it.** An app that carries a public key refuses any version not signed with its private half, so with a different key everyone would have to download the next version by hand.

A fork that publishes its own versions needs its own key, or that file empty, and its address in `REPO`, in `src-tauri/src/updater.rs`.
