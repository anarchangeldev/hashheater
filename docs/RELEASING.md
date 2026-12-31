# Releasing

A release is one tag, built by three machines:

| Platform | Built by | Updater signature |
| --- | --- | --- |
| Linux (AppImage, deb, rpm) | GitHub Actions, on the tag | CI (`TAURI_SIGNING_PRIVATE_KEY` secret) |
| Windows (NSIS installer, MSI) | GitHub Actions; or `scripts/build-windows.ps1` | CI, or the script on the key PC |
| macOS (universal app, dmg) | a Mac: `scripts/build-mac.sh` | `scripts/sign-and-publish.ps1` on the key PC |

The desktop app's updater only installs packages signed with the HashHeater
updater key. The private key lives in the `TAURI_SIGNING_PRIVATE_KEY`
Actions secret and on one maintainer PC (Windows, in
`%USERPROFILE%\.tauri\hashheater-updater.key`, no password). It never goes
into the repo, chat, a log or another machine: the Mac never signs, it
prints SHA-256 sums that the key PC checks before signing.

All builds use `--locked`, build the exact tag in a clean worktree, and
remap local paths (`--remap-path-prefix` for the home directory, cargo
home, rustup home and the build directory). The local scripts then scan
the built programs and bundles and refuse to finish if a local path (home
directory, user name, repository path) is still in them.

## Steps

1. Bump the version in `Cargo.toml` (workspace) and
   `crates/gui/tauri.conf.json`, run `cargo check` so `Cargo.lock` follows,
   commit. The workflows and scripts check the version against the tag and
   do not patch it.
2. Tag and push: `git tag -a vX.Y.Z -m "HashHeater X.Y.Z" && git push origin vX.Y.Z`.
3. The Release workflow builds Linux and Windows, signs their updater
   bundles and creates the release as a draft with `latest.json`
   (`sign-and-publish.ps1` publishes it in step 6, once the Mac build is in). Linux is
   required; if Windows fails, the release still goes out (see step 5).
   There is no macOS job: GitHub's macOS runners are often out of
   capacity, and a job waiting for one would hold the release back.
4. On the Mac, from an up-to-date checkout of `main`:

   ```sh
   scripts/build-mac.sh vX.Y.Z --upload
   ```

   It builds the universal app and CLI, checks them, uploads
   `HashHeater_X.Y.Z_universal.dmg`, `HashHeater_universal.app.tar.gz` and
   `hashheater-universal-apple-darwin` to the release, and prints the
   SHA-256 sums plus the exact command for step 6. Without `--upload` it is
   a dry run; the files stay in `dist/vX.Y.Z/`.
5. Only if the Windows CI build failed (or to rebuild it locally), on the
   key PC:

   ```powershell
   .\scripts\build-windows.ps1 -Tag vX.Y.Z -Upload
   ```

   It builds the NSIS installer, the MSI and the CLI, signs the installer
   for the updater, verifies the signature, checks for local paths and
   uploads (replacing CI's files of the same name). Without `-Upload` it is
   a dry run into `dist\vX.Y.Z\`.
6. On the key PC, with the SHA-256 the Mac printed and the release notes:

   ```powershell
   .\scripts\sign-and-publish.ps1 -Tag vX.Y.Z -Sha256 @{ 'HashHeater_universal.app.tar.gz' = '<sha256 from the Mac>' } -NotesFile notes.md
   ```

   It downloads every updater bundle in the release, checks the given
   SHA-256 sums, signs the bundles that have no `.sig` yet (only if their
   SHA-256 was given and matches), verifies all signatures against the
   public key in `tauri.conf.json` and the release version, uploads the new
   `.sig` files and a fresh `latest.json` with the platforms present
   (`windows-x86_64`; `darwin-aarch64` and `darwin-x86_64` both pointing at
   the universal bundle; `linux-x86_64`), and sets the release notes. Add
   `-DryRun` first to see what it would do.

Release notes: no italics, and a `## Česky` section with the Czech text.
`sign-and-publish.ps1` refuses a notes file that breaks either rule and
warns about the current notes when no file is given.

## Details

- Build directory: the scripts build in `<checkout>-build` (a git worktree
  of the tag next to the checkout; override with `-BuildDir` /
  `BUILD_DIR=`). Its `target/` is kept between releases for speed;
  everything else is reset to the tag on each run.
- Output: `dist/vX.Y.Z/` and `dist/SHA256SUMS-vX.Y.Z-<platform>.txt` in the
  checkout (ignored by git).
- Windows signing: `tauri build` would sign the updater bundle itself but
  asks `Password:` interactively on Windows (PowerShell drops environment
  variables set to `""`, so the empty password never arrives). The script
  builds with `createUpdaterArtifacts: false` and signs afterwards with
  `node scripts/release-tools.mjs sign`, which reads the key file and hands
  the key and the empty password only to the signing process, with stdin
  closed. For the NSIS installer that is the same as what `tauri build`
  produces: the updater bundle is the installer itself.
- Mac updater bundle: `HashHeater_universal.app.tar.gz` is the `.app`
  packed with `tar` (no AppleDouble files, no owner names), as
  `tauri build` would pack it.
- `scripts/release-tools.mjs` also verifies signatures (`verify`), scans for
  local paths (`scan`), prints SHA-256 (`sha256`) and writes `latest.json`
  (`latest-json`); see the comment at its top.
