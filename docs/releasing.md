# Releasing Connected and automatic updates

Updates come from **GitHub Releases**. A GitHub Actions workflow ([.github/workflows/release.yml](../.github/workflows/release.yml)) builds the installer when you push a version tag. It signs the update and attaches `latest.json`. The app's updater (`tauri-plugin-updater`) reads that file and only installs updates signed with your key.

The app never updates silently. It says that an update is available, and the user chooses to install it. A running remote session is never interrupted by an update.

## One-time setup

1. **Create the GitHub repository** and push the code to it.

2. **Generate the update-signing key** on your own PC. Keep the private key out of the repository.

   ```powershell
   npx tauri signer generate -w "$env:USERPROFILE\.tauri\connected-updater.key"
   ```

   Choose a password when asked. This writes two files:
   - `connected-updater.key` is the **private** key. Back it up somewhere safe. If you lose it, already-installed copies can't be updated any more, and users would have to reinstall by hand.
   - `connected-updater.key.pub` is the public key.

3. **Put the public key and your repository in** [src-tauri/tauri.conf.json](../src-tauri/tauri.conf.json), under `plugins.updater`:
   - `pubkey`: the full contents of `connected-updater.key.pub`.
   - `endpoints`: replace `OWNER/REPO` with your repository, for example `https://github.com/jane/connected/releases/latest/download/latest.json`.

   While these still hold the placeholders, the app treats updates as not set up and hides the update check.

4. **Add two repository secrets** (GitHub → Settings → Secrets and variables → Actions):
   - `TAURI_SIGNING_PRIVATE_KEY`: the contents of `connected-updater.key`.
   - `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`: the password from step 2.

If the repository is **private**, the app can't download `latest.json` without a token. Make releases public, or use a separate public repository just for releases.

## Each release

1. Bump the version in **both** [src-tauri/tauri.conf.json](../src-tauri/tauri.conf.json) (`version`) and [package.json](../package.json). The updater compares versions, so the new one must be higher.
2. Commit, then tag and push:

   ```powershell
   git tag v0.2.0
   git push origin v0.2.0
   ```

3. The workflow runs the tests and builds `Connected_0.2.0_x64-setup.exe` plus macOS `.dmg`/`.app.tar.gz` for Apple Silicon and Intel, each with its `.sig`. It then creates one **draft** release with a `latest.json` covering all platforms. Without Apple secrets the macOS builds are ad-hoc signed, which is free; see [macos.md](macos.md#distributing-to-other-macs).
4. Check the draft on GitHub, write release notes, and **publish** it. Installed apps see the update only after it's published.

## Code signing (optional, recommended)

The update signature above only protects updates. Windows SmartScreen also warns about an installer that isn't signed with an Authenticode certificate. To remove that warning, buy a code-signing certificate, or use Azure Trusted Signing. Then add the certificate settings to `bundle.windows` in `tauri.conf.json` and the matching secrets to the workflow. Without one, users will see "Windows protected your PC" until the app builds up a reputation.

## Local builds

On Windows, build the installer with `npm run installer`. It also builds `connected-service.exe` and puts it in the installer; plain `npm run tauri build` leaves the service out. Either works without any key. Updater artifacts are only produced in CI, because the workflow passes `createUpdaterArtifacts` itself.

## Updating the service

An app update replaces `connected-service.exe` in the app folder, but a service that's already installed runs its own copy in `%ProgramFiles%\Connected\Service`. That copy only changes when the service is reinstalled. If a release changes the service, say so in the release notes: users with the service should remove and reinstall it in **Settings → Security**.
