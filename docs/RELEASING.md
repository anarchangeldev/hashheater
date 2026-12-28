# Releasing

1. Bump the version in `Cargo.toml` (workspace) and `crates/gui/tauri.conf.json`.
2. Tag and push: `git tag -a vX.Y.Z -m "HashHeater X.Y.Z" && git push origin vX.Y.Z`.
3. The Release workflow builds Windows, Linux and (if a runner is free) a
   universal macOS app, signs the updater bundles and publishes the release
   with `latest.json`. Release notes: no italics; add a `## Česky` section.

The desktop app's updater only installs packages signed with the HashHeater
updater key; the private key lives in the `TAURI_SIGNING_PRIVATE_KEY`
Actions secret and one maintainer machine. It never goes into the repo,
chat or another machine.

## When GitHub has no macOS runner

The macOS job is optional: the release goes out without it. Add the Mac
build afterwards from a Mac:

```sh
git fetch --tags && git checkout vX.Y.Z
rustup target add aarch64-apple-darwin x86_64-apple-darwin
(cd ui && npm ci)
cd crates/gui
node ../../ui/node_modules/@tauri-apps/cli/tauri.js build --target universal-apple-darwin \
  --config '{"bundle":{"createUpdaterArtifacts":false}}'
cd ../..
tar -czf HashHeater_universal.app.tar.gz -C target/universal-apple-darwin/release/bundle/macos HashHeater.app
for t in aarch64-apple-darwin x86_64-apple-darwin; do cargo build --release -p hashheater --features embed-ui --target $t; done
lipo -create -output hashheater-universal-apple-darwin \
  target/aarch64-apple-darwin/release/hashheater target/x86_64-apple-darwin/release/hashheater
gh release upload vX.Y.Z target/universal-apple-darwin/release/bundle/dmg/HashHeater_X.Y.Z_universal.dmg \
  HashHeater_universal.app.tar.gz hashheater-universal-apple-darwin
shasum -a 256 HashHeater_universal.app.tar.gz
```

Then, on the machine with the signing key: download
`HashHeater_universal.app.tar.gz`, check its SHA-256 against the Mac's, sign
it (`tauri signer sign -f <key> -p "" HashHeater_universal.app.tar.gz`),
upload the `.sig`, and re-upload `latest.json` with `darwin-aarch64` and
`darwin-x86_64` entries pointing at the bundle.
