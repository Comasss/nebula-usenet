# Publishing a version

`.github/workflows/build.yml` builds and tests every push. A push to `main` also publishes the version in `src-tauri/tauri.conf.json`, if it isn't published yet: the Release with its files and the Docker image. The apps then offer it to everyone.

## Steps

1. Bump the version. It has to be the same in `src-tauri/tauri.conf.json`, `Cargo.toml` (`[workspace.package]`) and `package.json`; the build stops if it isn't. Then update both lockfiles:

   ```bash
   npm version 1.14.0 --no-git-tag-version   # package.json and package-lock.json
   cargo update --workspace                  # Cargo.lock
   ```

2. Write what's new in `docs/releases/v1.14.0.md`. It goes at the top of the Release and in the update window of the app, which shows headings, lists and plain paragraphs, one per line.
3. Merge to `main` once the branch is green.

A published version never changes. Pushing to `main` again without a new number builds and tests, and publishes nothing. If something goes wrong halfway, nothing is visible yet (the Release is a draft until all its files are uploaded): run the failed jobs again from the **Actions** tab, or push the fix.

GitHub can also enforce it: **Settings → General → Releases → Enable release immutability** locks the files and the tag of every new Release.

## Checking where a file came from

Every Release has `SHA256SUMS.txt`, and the build certifies each file with [GitHub's artifact attestations](https://docs.github.com/actions/security-for-github-actions/using-artifact-attestations). To check that a file was built by this repository, and from which commit:

```bash
gh attestation verify Nebula_1.13.0_x64-setup.exe --repo Comasss/nebula-usenet
```

## Signing updates (optional)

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
