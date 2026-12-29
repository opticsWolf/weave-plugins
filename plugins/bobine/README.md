<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../assets/brand/bobine/bobine-lockup-dark.svg">
  <img src="../../assets/brand/bobine/bobine-lockup-light.svg" alt="Bobine" height="110">
</picture>

# Bobine plugin (`bobine-plugin`)

[![Release](https://img.shields.io/github/v/release/opticsWolf/weave-plugins?filter=bobine-v*&label=release&labelColor=1A1330&color=F0702E)](https://github.com/opticsWolf/weave-plugins/releases?q=bobine-v)
[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-A440EA?labelColor=1A1330)](../../LICENSE)
[![Rust 1.97+](https://img.shields.io/badge/rust-1.97%2B-F6A821?labelColor=1A1330&logo=rust&logoColor=white)](../../Cargo.toml)
[![Plugin for Weave 0.3](https://img.shields.io/badge/plugin%20for-Weave%200.3-EE3F7F?labelColor=1A1330)](https://github.com/opticsWolf/Weave)
[![Needs Embroider 0.2](https://img.shields.io/badge/needs-Embroider%200.2-D92E6B?labelColor=1A1330)](../embroider)
[![CI](https://img.shields.io/github/actions/workflow/status/opticsWolf/weave-plugins/ci.yml?branch=main&label=ci&labelColor=1A1330)](https://github.com/opticsWolf/weave-plugins/actions/workflows/ci.yml)
[![Website](https://img.shields.io/badge/website-Bobine-F0702E?labelColor=1A1330)](https://opticswolf.github.io/weave-plugins/bobine/)

Bobine's document converter (PDF, Office, JATS/HTML and text to Markdown with
staged assets) as a Weave plugin set. It runs in two modes:

- **Standalone HTTP host** — `bobine-plugin --listen <addr>` serves the same
  converter wire as Silk's `silk-onnx-serve` (`GET /health`,
  `POST /v1/convert`, `POST /admin/shutdown`). Silk's converter client only
  needs a binary/address swap: the CLI accepts `--listen`, `--idle 0`,
  `--device`, `--cache-dir`, `--models-dir` and `--token-stdin`.
- **weave-node 2.0 service** — `bobine-plugin --weave-node` is the service
  component declared in `weave-plugin.toml`. It binds its own loopback HTTP
  port (serving the same wire) and speaks the framed weave-node 2.0 protocol on
  stdin/stdout. Standard output carries only protocol frames; logs go to
  stderr.

```sh
bobine-plugin --listen 127.0.0.1:0 --device cpu --idle 0
# stdout, one line: {"url":"http://127.0.0.1:52341","pid":12345}
```

## Routes

| Route | Serves | Shape |
|---|---|---|
| `GET /health` | — | `{ok, status, engine:"bobine", engine_version, crate_version, bobine_version, embroider_version, ort_version, ort_crate_version, ort_dylib, ort_dylib_exists, ort_source, providers, device, requested_device, warm_converters[], exposed, warning, auth}` |
| `POST /v1/convert` | bobine | NDJSON: `{"page","total"}` lines, then the result `{md_path, image_dir, page_count, image_count, data_files, document:true, describe, report, warnings}` or `{"error", "path"}` |
| `POST /admin/shutdown` | — | `{ok:true, shutting_down:true}`; the host stops after answering |

`/v1/convert` takes `{path, output_dir, settings?}` where `settings` is a
bobine `ConverterConfig` override object. One warm converter is kept per
canonical settings key, serialised per key and closed when idle. `/health`
never waits for a converter in use: a busy converter reports `"busy": true`
with no `describe`.

The admin route is guarded by a loopback `Host` and, whenever a token was
configured, `Authorization: Bearer <token>` (legacy token-on-loopback is
preserved). On a loopback bind every route refuses a non-loopback `Host` with
`421` (DNS rebinding). A non-loopback bind requires an admin token
(`--token-stdin`, `BOBINE_PLUGIN_TOKEN` or `SILK_ONNX_TOKEN`) or startup is
refused; once configured it warns on stderr and in `/health` (`exposed: true`).

## Flags

| Flag | Default | Meaning |
|---|---|---|
| `--listen <ADDR>` | `127.0.0.1:0` | standalone bind address; port 0 prints the bound URL as one JSON line on stdout |
| `--host <HOST>` / `--port <PORT>` | — | overrides the host/port parts of `--listen` |
| `--weave-node` | — | service-child mode (binds its own loopback HTTP port; nothing else on stdout) |
| `--device <WORD>` | `auto` | `auto`, `cpu` or `cuda`; seeds the converter's default device and is echoed by `/health` (`auto` resolves to `cpu` or `cuda` from the runtime providers; never `auto`). A request's own `settings.device` still overrides it |
| `--cache-dir <DIR>` | hub default | Hugging Face hub cache (alias `--models-dir`) |
| `--idle <SECS>` | `600` | close an idle converter after this long; `0` keeps converters until exit |
| `--token-stdin` | off | read the admin bearer token from one line on stdin (standalone only; EOF on stdin also stops the host) |
| `-h, --help` / `-V, --version` | — | usage / `bobine-plugin 0.2.2 (bobine 0.13.2, embroider 0.17.2)` |

Without `--token-stdin` the admin token is read from `BOBINE_PLUGIN_TOKEN`,
falling back to `SILK_ONNX_TOKEN`. The token is never logged or published;
`/health` says only `"auth": "bearer"` or `"auth": "none"`.

## ONNX Runtime (D11)

Bobine does not ship ONNX Runtime again. At startup the host resolves the
shared library in this order:

1. `ORT_DYLIB_PATH`, when set (must name a usable library);
2. the installed `opticswolf/embroider` plugin directory,
   `$WEAVE_USER_PLUGIN_DIR/opticswolf/embroider/` when set, otherwise
   `<home>/.weave/plugins/opticswolf/embroider/` (Weave's plugin install
   layout), searched for the platform's ONNX Runtime shared library;
3. otherwise startup fails with a message naming `opticswolf/embroider`.

It never falls back to a bundled copy or a system/pip install. The resolved
path is written back to `ORT_DYLIB_PATH` before bobine/ort touches the library,
and `/health` reports `ort_dylib`, `ort_dylib_exists` and `ort_source`
(`env` or `embroider`).

Both `bobine` 0.13.2 and `embroider` 0.17.2 pin `ort =2.0.0-rc.13`.
The library is asked for its version at startup, before anything is served:
1.28 or newer is needed, and an older one stops the host with a message naming
the file. `/health` reports it as `ort_version`, alongside `ort_crate_version`.

## Discovery file

After the HTTP listener is bound (in both modes), the host atomically writes
`<state_dir>/bobine.json` through `plugin-common`'s shared discovery helper
(the same convention as embroider):

```json
{
  "url": "http://127.0.0.1:52341",
  "pid": 12345,
  "version": "0.2.2",
  "engine_version": "0.13.2",
  "ort_version": "1.28.0",
  "started_at": 1766300000
}
```

`<state_dir>` is `WEAVE_PLUGINS_STATE_DIR` when set, else the platform state
directory (`dirs::state_dir()`, falling back to `dirs::data_local_dir()` and
then the temp directory) with `weave-plugins` appended. The record is removed
on a clean exit (`/admin/shutdown`, Ctrl+C/SIGTERM, parent closing stdin with
`--token-stdin`, or the weave-node host sending `bye` / closing stdin).

## Node kind: `bobine.convert`

`weave-plugin.toml` declares one service component (`weave-node 2.0`,
`--weave-node`) exposing `bobine.convert`, with capabilities `fs`, `threads`
and `gpu`. It shares the process-wide warm converter pool with `/v1/convert`.

- **Inputs / controls**: `path` (bidirectional `filepath` path control),
  `output_dir` (bidirectional `dirpath` folder control; empty means
  `<parent>/<stem>_converted`), `settings` (multiline JSON object, default
  `{}`).
- **Displays**: `preview` (Markdown display), `progress` (0..1, with page
  messages and any conversion warnings when a run degrades).
- **Outputs**: `markdown` (string), `md_path` (`filepath`), `assets_dir`
  (`dirpath`), `assets` (JSON list of staged image + data files), `data_files`
  (JSON list of Excel CSV/JSON siblings), `page_count` (int), `image_count`
  (int).
- Long conversions detach when the host offers a live channel: the service
  replies `detached` with the instance id, sends instance-tagged progress and
  preview frames, and ends with `finished` outputs or an error. Cancellation is
  checked through bobine's `should_continue` gate between pages.

`weave-plugin.toml` keeps `requires = ["opticswolf/embroider >=0.2, <0.3"]`.

## Tests

```sh
cargo test -p bobine-plugin
# Live Office/PDF conversion (ignored by default):
export ORT_DYLIB_PATH='<venv>/Lib/site-packages/onnxruntime/capi/onnxruntime.dll'
cargo test -p bobine-plugin --test live -- --ignored --nocapture
```

Offline tests start the real binary on port `0` with a dummy `ORT_DYLIB_PATH`
and an isolated `WEAVE_PLUGINS_STATE_DIR`, cover the HTTP wire, admin guard,
ORT lookup, discovery lifecycle, the weave-node handshake/describe/bye/EOF and
sync + detached `bobine.convert` computes. Tests that open ONNX sessions are
`#[ignore]`d.
