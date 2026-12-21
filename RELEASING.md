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
| `linux-x86_64` | `ubuntu-latest` | `craie-v0.1.0-linux-x86_64.tar.gz` |
| `macos-aarch64` | `macos-latest` | `craie-v0.1.0-macos-aarch64.tar.gz` |

(Replace `craie` with `embroider` or `bobine` and keep the binary name from
the table above.) Each archive unpacks into a directory containing:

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
archive variants, never separate plugins. The bobine archive ships no ONNX
Runtime of its own: it requires `opticswolf/embroider` and loads the library
from embroider's install directory (`ORT_DYLIB_PATH`).

Compute a lowercase 64-character hex SHA-256 of each archive and publish both
the archive and its digest as GitHub release assets on the tag:

```sh
sha256sum craie-v0.1.0-linux-x86_64.tar.gz
shasum -a 256 craie-v0.1.0-macos-aarch64.tar.gz
certutil -hashfile craie-v0.1.0-windows-x86_64.zip SHA256
```

## Feeding Weave's `packaging/plugins.json`

Weave's release catalog is `packaging/plugins.json` (schema
`packaging/plugins.schema.json`, format `weave-plugin-catalog-1`). Add or
update one entry per released plugin version after the assets exist, using
the published asset URL and SHA-256:

```json
{
  "id": "opticswolf/craie",
  "version": "0.1.0",
  "weave": ">=0.3,<0.4",
  "contracts": { "weave-node": "1.4" },
  "platforms": {
    "windows-x86_64": {
      "url": "https://github.com/opticsWolf/weave-plugins/releases/download/craie-v0.1.0/craie-v0.1.0-windows-x86_64.zip",
      "sha256": "<64 lowercase hex>"
    },
    "linux-x86_64": {
      "url": "https://github.com/opticsWolf/weave-plugins/releases/download/craie-v0.1.0/craie-v0.1.0-linux-x86_64.tar.gz",
      "sha256": "<64 lowercase hex>"
    },
    "macos-aarch64": {
      "url": "https://github.com/opticsWolf/weave-plugins/releases/download/craie-v0.1.0/craie-v0.1.0-macos-aarch64.tar.gz",
      "sha256": "<64 lowercase hex>"
    }
  }
}
```

Embroider's entry has no `requires`; bobine's entry adds
`"requires": { "opticswolf/embroider": ">=0.1,<0.2" }`; Craie has no
`requires` because embroider is optional for it (semantic ranking uses it
only when installed, found through the host-published address or the
standalone discovery file). Craie's `calls` can name the contracts it serves
once the handlers land. The catalog is checked
by Weave's `plugins.ensure` and by the release consistency check (M8): every
`requires` must resolve to a compatible catalog entry, and every `calls`
contract must be served by a version in range.

`.github/workflows/release.yml` is a stub triggered by `craie-v*`,
`embroider-v*` and `bobine-v*` tags. It builds the matching package on
Windows, Linux and macOS and uploads staged workflow artifacts; creating the
GitHub release, hashing archives and editing Weave's `packaging/plugins.json`
remain manual until the release script is filled in.
