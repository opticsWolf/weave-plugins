# Releasing weave-plugins

Each plugin releases independently. A release is one Git tag on `main` after
green CI, plus per-platform archives whose SHA-256 digests feed Weave's
`packaging/plugins.json` catalog (§7.5, §10.1).

## Tag scheme

| Plugin | Tag | Manifest id | Binary |
|---|---|---|---|
| Craie | `craie-v0.1.0`, `craie-v0.1.1`, ... | `opticswolf/craie` | `craie` |
| Embroider | `embroider-v0.1.0`, ... | `opticswolf/embroider` | `embroider` |
| Bobine | `bobine-v0.1.0`, ... | `opticswolf/bobine` | `bobine-plugin` |
| Brocart | `brocart-v0.1.0`, ... | `opticswolf/brocart` | `brocart` |
| Gossamer | `gossamer-v0.1.0`, ... | `opticswolf/gossamer` | `gossamer-plugin` |

## Current release pairing (2027-01-02)

| Component | Version | Tag |
|---|---|---|
| Weave | 0.3.0 | `v0.3.0` (Weave repository) |
| CodeRadar | 0.20.6 | crates.io |
| OKFgraph | 0.21.5 | crates.io |
| embroider (engine) | 0.17.2 | crates.io |
| bobine (engine) | 0.13.2 | crates.io |
| gossamer-web (library) | 0.15.1 | crates.io |
| weave-plugin | 1.3 | — |
| Craie | 0.3.1 | `craie-v0.3.1` (supersedes `craie-v0.3.0` and older) |
| Embroider | 0.2.2 | `embroider-v0.2.2` (supersedes `embroider-v0.2.1` and older) |
| Bobine | 0.2.2 | `bobine-v0.2.2` (supersedes `bobine-v0.2.1` and older) |
| Brocart | 0.1.3 | `brocart-v0.1.3` (supersedes `brocart-v0.1.2` and older) |
| Gossamer | 0.1.0 | `gossamer-v0.1.0` |

The four M8 plugin tags (`craie-v0.1.0`, `embroider-v0.2.0`, `bobine-v0.2.0`,
`brocart-v0.1.0`) point at the same `main` commit. Brocart 0.1.2 is a
follow-up patch on `main` that supersedes `brocart-v0.1.0` and
`brocart-v0.1.1`; neither has release archives, and both tags stay on their
original commits and are never moved. `craie-v0.3.0` has no release archives
either: it was tagged before CI on `main` was green. 0.3.1 also fixes the
check for a missing Git author.
Craie, Embroider and
Bobine keep `weave-plugin 1.2` manifests, which `weave-plugin 1.3` hosts load;
Brocart's manifest opts into format `weave-plugin 1.3` for its `[[port_type]]`
declaration. The workspace pins `weave-node` to Weave tag `v0.3.0`.

The version in the tag is the plugin set's version: keep it in step with the
matching `weave-plugin.toml` `[plugin] version` and crate version before
tagging. Tags are created only on a green `main` commit and only after the
plugin's own behaviour is implemented; do not create tags for the scaffolding
commit. Tags are pushed as `git push origin craie-v0.1.0` (one tag per
release).

## Per-platform archives

Build archives for each supported target platform, one archive per plugin
version and platform:

| Platform key | Runner | Archive |
|---|---|---|
| `windows-x86_64` | `windows-latest` | `craie-v0.1.0-windows-x86_64.zip` |
| `linux-x86_64` | `ubuntu-latest` | `craie-v0.1.0-linux-x86_64.zip` |
| `macos-aarch64` | `macos-latest` | `craie-v0.1.0-macos-aarch64.zip` |

(Replace `craie` with `embroider`, `bobine`, `brocart` or `gossamer` and keep the binary name from
the table above.) Every platform uses a zip archive because Weave's installer
(`weave-plugin/src/provision.rs`) only unpacks zip: it rejects symlink entries
and restores Unix mode bits on Unix. Archives therefore contain no symlinks,
and on Linux/macOS store the executable mode for `bin/<binary>` (the runners
create them with `zip -X -r` so the mode survives Weave's unpacking). Each
archive unpacks into a directory containing:

```text
weave-plugin.toml
bin/<binary>                 # bin/<binary>.exe on Windows; update path in the manifest
LICENSE
LICENSES/AGPL-3.0-only.txt
```

For Windows, the manifest inside the archive names `bin/<binary>.exe` as its
component `path`; the source manifest uses the extension-less `bin/<binary>`.

Embroider's archive also carries the ONNX Runtime shared library it loads
dynamically on that platform; GPU execution-provider variants are separate
archive variants, never separate plugins. The pinned runtime is ONNX Runtime
1.28.0, the version `ort =2.0.0-rc.13` expects, from the official
`microsoft/onnxruntime` CPU release assets (the version and each asset's
SHA-256 are pinned in `.github/workflows/release.yml`). The library is placed
next to the binary in `bin/` (`onnxruntime.dll` with
`onnxruntime_providers_shared.dll` on Windows,
`libonnxruntime.so.1.28.0` with `libonnxruntime_providers_shared.so` on Linux,
`libonnxruntime.1.28.0.dylib` on macOS). These are the real library files, not
the distribution's symlink chain: embroider's lookup finds the Linux
`libonnxruntime.so.1.28.0` by its versioned `.so.` name and the macOS
`libonnxruntime.1.28.0.dylib` by its versioned `.dylib` name. Its `LICENSE` and
`ThirdPartyNotices.txt` ship as `LICENSES/onnxruntime-LICENSE.txt` and
`LICENSES/onnxruntime-ThirdPartyNotices.txt`. The bobine archive ships no ONNX
Runtime of its own: it requires `opticswolf/embroider` and loads the library
from embroider's install directory (`ORT_DYLIB_PATH`). The brocart archive also
ships no ONNX Runtime of its own: it requires `opticswolf/embroider >=0.2, <0.3`
and reaches text, image and rerank lanes over embroider's HTTP wire. Its graph
engine links OpenSSL 3: statically on Windows and macOS (the licence ships as
`LICENSES/openssl-LICENSE.txt`), and as the system `libssl.so.3` on Linux.

Compute a lowercase 64-character hex SHA-256 of each archive and publish both
the archive and its digest as GitHub release assets on the tag:

```sh
sha256sum craie-v0.1.0-linux-x86_64.zip
shasum -a 256 craie-v0.1.0-macos-aarch64.zip
certutil -hashfile craie-v0.1.0-windows-x86_64.zip SHA256
```

## Feeding Weave's `packaging/plugins.json`

Weave's release catalog is `packaging/plugins.json` (schema
`packaging/plugins.schema.json`, format `weave-plugin-catalog-1`). Add or
update one entry per released plugin version after the assets exist, using
the published asset URL and SHA-256 (shown for Craie 0.1.0):

```json
{
  "id": "opticswolf/craie",
  "version": "0.1.0",
  "weave": ">=0.3,<0.4",
  "contracts": { "weave-node": "2.0" },
  "platforms": {
    "windows-x86_64": {
      "url": "https://github.com/opticsWolf/weave-plugins/releases/download/craie-v0.1.0/craie-v0.1.0-windows-x86_64.zip",
      "sha256": "<64 lowercase hex>"
    },
    "linux-x86_64": {
      "url": "https://github.com/opticsWolf/weave-plugins/releases/download/craie-v0.1.0/craie-v0.1.0-linux-x86_64.zip",
      "sha256": "<64 lowercase hex>"
    },
    "macos-aarch64": {
      "url": "https://github.com/opticsWolf/weave-plugins/releases/download/craie-v0.1.0/craie-v0.1.0-macos-aarch64.zip",
      "sha256": "<64 lowercase hex>"
    }
  }
}
```

Embroider's entry has no `requires`; bobine's and brocart's entries add
`"requires": { "opticswolf/embroider": ">=0.2,<0.3" }`; brocart's entry also
carries `"contracts": { "weave-node": "2.0", "okf-ops": "1" }` because its
service child serves the OKFgraph op contract through its per-graph owners.
Gossamer's entry has no `requires` and carries
`"contracts": { "weave-node": "2.0", "gossamer-rpc": "1" }`. Craie has no
`requires` because embroider is optional for it (semantic ranking uses it
only when installed, found through the host-published address or the
standalone discovery file). Craie's `calls` can name the contracts it serves
once the handlers land. The catalog is checked
by Weave's `plugins.ensure` and by the release consistency check (M8): every
`requires` must resolve to a compatible catalog entry, and every `calls`
contract must be served by a version in range.

## Automated release workflow

`.github/workflows/release.yml` runs on pushes of `craie-v*`, `embroider-v*`,
`bobine-v*`, `brocart-v*` and `gossamer-v*` tags, and can be dispatched
manually with a `tag` input to rebuild an existing tag without moving it:

```sh
gh workflow run release.yml --ref main -f tag=embroider-v0.2.0
gh workflow run release.yml --ref main -f tag=embroider-v0.2.0 -f dry_run=true
```

A dispatch uses the workflow file from the ref it is dispatched on (`main`)
and checks the source out at the tag. `dry_run` (default `false`) skips only
the final GitHub release step; the build, archive, smoke test, hashes and
printed catalog entry still run.

The workflow:

1. Resolves the plugin, binary, manifest and semver version from the tag and
   checks the manifest declares the same version.
2. Builds the plugin on `windows-latest`, `ubuntu-latest` and `macos-latest`,
   stages the archive layout above (rewriting the Windows manifest path to
   `bin/<binary>.exe`, and adding embroider's pinned ONNX Runtime real library
   files and licenses), and creates `<tag>-windows-x86_64.zip`,
   `<tag>-linux-x86_64.zip` and `<tag>-macos-aarch64.zip`. The Unix zips are
   built with `zip -X -r` so the executable mode of `bin/<binary>` is stored.
3. Smoke-tests each unpacked zip: checks the zip entries contain no symlinks,
   require the executable bits on the Unix `bin/<binary>`, unpacks the zip
   (`unzip` on Linux/macOS, `7z` on Windows), verifies the binary is
   executable and runs `<binary> --version`; for embroider it also starts
   `--listen 127.0.0.1:0`, reads the startup JSON line, checks `GET /health`
   reports the bundled ORT library path (`ort_dylib` exists and matches
   `bin/<library>`), and shuts the host down through `POST /admin/shutdown`.
   Bobine's smoke test is `--version` (it loads embroider's ORT at runtime).
   Brocart starts `--listen 127.0.0.1:0 --idle-exit 0`, reads the startup JSON
   line, checks `GET /health` reports `engine: "brocart"` and the okfgraph
   version, and shuts the host down through `POST /admin/shutdown`.
   Gossamer runs `--version` and checks that `contract` prints the
   `gossamer-rpc` 1.0 contract with `gossamer.status`.
4. In a final job with `permissions: contents: write`, computes the lowercase
   SHA-256 of every archive, writes `<archive>.sha256` files and a
   `SHA256SUMS`, prints the matching `packaging/plugins.json` entry into the
   job summary, and creates or updates the GitHub release for the tag with all
   archives and digests attached (`gh release create`, or
   `gh release upload --clobber` when the release already exists).

What stays manual: creating the tag on a green `main` commit, and copying the
printed entry from the job summary into Weave's `packaging/plugins.json` (then
running Weave's catalog consistency check). This repository never edits
Weave's catalog.
