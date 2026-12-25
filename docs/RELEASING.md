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

## Signing updates (recommended)

The app never installs an update that doesn't match its checksum. The checksums are in the same Release as the files, though, so whoever managed to change one could change the other. With a signing key that isn't in the Releases, the app also refuses that. It takes five minutes, once:

1. Create the key on your computer (OpenSSL 3; Git for Windows includes it) and print its public half:

   ```bash
   openssl genpkey -algorithm ed25519 -out nebula-update.pem
   openssl pkey -in nebula-update.pem -pubout -outform DER | tail -c 32 | base64
   ```

2. In the repository, **Settings → Secrets and variables → Actions**:
   - a **secret** `UPDATE_SIGNING_KEY` with the whole contents of `nebula-update.pem`;
   - a **variable** `UPDATE_PUBLIC_KEY` with the line printed by the second command.
3. Keep `nebula-update.pem` somewhere safe outside the repository (a password manager is fine), and never paste it anywhere else.

From the next version on, the apps carry the public key and only accept updates signed with that one. Signing starts with that version too, so updating to it works as always.

**Don't lose the key or change it.** An app that carries a public key refuses any version not signed with its private half, so with a different key everyone would have to download the next version by hand. If you set only one of the two values, or they don't match, the build stops before publishing.
