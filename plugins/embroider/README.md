<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../assets/brand/embroider/embroider-lockup-dark.svg">
  <img src="../../assets/brand/embroider/embroider-lockup-light.svg" alt="Embroider" height="110">
</picture>

# `embroider` plugin

[![Release](https://img.shields.io/github/v/release/opticsWolf/weave-plugins?filter=embroider-v*&label=release&labelColor=1A1330&color=D92E6B)](https://github.com/opticsWolf/weave-plugins/releases?q=embroider-v)
[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-A440EA?labelColor=1A1330)](../../LICENSE)
[![Rust 1.97+](https://img.shields.io/badge/rust-1.97%2B-F2569B?labelColor=1A1330&logo=rust&logoColor=white)](../../Cargo.toml)
[![Plugin for Weave 0.3](https://img.shields.io/badge/plugin%20for-Weave%200.3-EE3F7F?labelColor=1A1330)](https://github.com/opticsWolf/Weave)
[![CI](https://img.shields.io/github/actions/workflow/status/opticsWolf/weave-plugins/ci.yml?branch=main&label=ci&labelColor=1A1330)](https://github.com/opticsWolf/weave-plugins/actions/workflows/ci.yml)
[![Website](https://img.shields.io/badge/website-Embroider-D92E6B?labelColor=1A1330)](https://opticswolf.github.io/weave-plugins/embroider/)

ONNX Runtime's one process in the Weave stack (plan D11, §10.1, §10.6). It
serves embroider's models over HTTP ("lane B"), so `weave-gpui.exe`, Craie and
Silk never link `ort` and every graph in Brocart draws from one copy of each
model. bobine's document converter is its own plugin (§10.7): `POST
/v1/convert` is **not** a route here.

The package is `embroider-plugin` (the workspace also links the `embroider`
crate) and the binary is `embroider`.

## Modes

| Mode | Started by | What it does |
|---|---|---|
| `embroider --weave-node` | Weave's plugin host (`mode = "service"`, `contract = "weave-node 2.0"`) | Binds `127.0.0.1:0`, serves the same HTTP wire, answers the weave-node 2.0 handshake with an empty declarations list, writes its discovery file, and exits cleanly on `bye` or closed stdin. |
| `embroider --listen <addr>` | Standalone Silk or `craie serve` | Binds `<addr>` (default `127.0.0.1:0`), prints exactly one JSON line on stdout (`{"url":"http://127.0.0.1:52341","pid":12345}`), everything else on stderr. |

```sh
embroider --listen 127.0.0.1:0 --model google/embeddinggemma-2 --dim 512
# stdout, one line: {"url":"http://127.0.0.1:52341","pid":12345}

embroider --weave-node
```

`--weave-node` is a service child: stdout is the weave-node frame protocol,
never the announcement line. Logs go to stderr, as in standalone mode.

## Routes

| Route | Serves | Shape |
|---|---|---|
| `GET /health` | — | `{ok, status, engine, engine_version, crate_version, ort_version, ort_dylib, ort_dylib_exists, providers, device, requested_device, loaded[], views[], pins{}, auth, exposed, warning, runtime{}}` |
| `GET /v1/models` (and `/models`) | identity | `{"object":"list","data":[identity, ...]}` — okfgraph's `docs/external-api.md` |
| `POST /v1/embeddings` | `embed` | OpenAI embeddings shape, `task`/`input_type`, `dimensions` must equal the served width |
| `POST /v1/images/embeddings` | `vision` | base64 images, one embedding each |
| `POST /v1/rerank` (and `/rerank`) | `rerank` | `{model, object, results:[{index, relevance_score}], usage}` — standard and TEI request dialects |
| `POST /v1/systemone` (and `/systemone`) | `decide`, `decide-laya`, `decide-2b` | llama.cpp's typed decisions |
| `POST /tokenize` | every text model | `{tokens:[...], count}`, capped at the ceiling; answered from the tokenizer, never behind the session lock an inference holds |
| `GET /views/{handle_id}/v1/models` (and `/models`) | one view | `{"object":"list","data":[…]}` — exactly one row: that view's own identity |
| `POST /views/{handle_id}/v1/embeddings`, `/v1/images/embeddings`, `/v1/rerank`, `/v1/systemone` | one view | the same wire as the unscoped routes, pinned to one loaded `(model, revision, precision, width, max_length)` |
| `POST /views/{handle_id}/tokenize` | one view | `{tokens, count}` from that view's tokenizer, capped at the view's ceiling |
| `POST /admin/load` | — | `{model_id, revision?, precision?, dim?, max_length?, partner_max_length?}` → `{ok, handle_id, model_id, kind, dim, max_length, precision, revision, device, space, refcount, engine_refcount, endpoint}` |
| `POST /admin/unload` | — | `{handle_id}` (or the `{model_id, …}` the load took) → `{ok, unloaded, view_refcount, engine_dropped}` |
| `POST /admin/shutdown` | — | `{ok, shutting_down: true}`; the server stops after answering |

A route asked for a model of another kind answers `501`; a malformed request
`400`; an unknown route `404`; a failed open or run `500`. The body limit is
32 MiB. `POST /v1/convert` is a `404` here; bobine serves it.

`/health` deliberately has no `warm_converters` field: the converter is a
separate plugin, and the Silk client parses `/health` as untyped JSON (it reads
specific keys, not a closed schema), so dropping the field keeps the model wire
compatible.

The `space` string in an identity is the vector-space pin
(`embroider/<model>@<revision>:<precision>:<dim>:<max_length>:<tuning>:v1`).
Equal `space` means identical vectors. `engine_version` is `0.17.1`, the
embroider crate this workspace pins.

### Wire compatibility with `silk-onnx-serve`

The model wire, status codes, body limit, admin guard, `--token-stdin` /
`SILK_ONNX_TOKEN` behavior and `{"url","pid"}` announcement line are unchanged
from Silk's `silk-onnx-serve`. The differences are:

- `--version` prints `embroider-plugin <version> (embroider 0.17.1)`. Keeping
  the package name avoids an earlier `embroider ` token that Silk's version
  parser would read as the engine version.
- `POST /v1/convert` moved to the bobine plugin.
- `/health` omits `warm_converters`.
- The non-loopback exposure warning names the model wire instead of
  `/v1/convert`.
- `weave-plugin 1.2` manifests (embroider, bobine, brocart, craie); Brocart's
  `weave-plugin 1.3` declares its `okf_graph` `[[port_type]]` schema.
- Loopback admin routes are open on embroider/brocart (Host-guarded) and
  token-guarded when configured on bobine; a non-loopback `--listen` requires
  an admin token (embroider/brocart require `--token-stdin`).
- `--weave-node` services keep their discovery record and stop cleanly on
  `bye`/EOF; `/admin/shutdown` is refused in service mode where Weave owns the
  process lifetime.
- `--reuse` (below) is an added flag; no existing flag changed.

## Discovery

Weave's host does not publish service addresses to other sets yet, so in
**both** modes `embroider` writes a per-user discovery record, atomically
after binding:

```text
<state_dir>/weave-plugins/embroider.json
```

`<state_dir>` is `dirs::state_dir()` (falling back to `dirs::data_local_dir()`
and then the temp directory), overridable with `WEAVE_PLUGINS_STATE_DIR`.
`crates/plugin-common` implements the same record for bobine and later Craie:

```json
{
  "url": "http://127.0.0.1:52341",
  "pid": 12345,
  "version": "0.2.1",
  "engine_version": "0.17.1",
  "ort_version": null,
  "started_at": 1766300000
}
```

`ort_version` is `null` because `ort` 2.0-rc exposes no version string through
its public API (the same reason `/health` reports `null`). A normal exit
removes the record; a crash leaves it, and `find_running` treats a record as
stale when its pid is gone or `GET /health` does not answer `200` within 750 ms
(a dead pid's record is deleted). `connect_or_spawn` is the tiny client helper:
it returns a healthy running record or calls the supplied spawn closure and
waits for one to appear.

**Second start (`--reuse`).** A second standalone `embroider --reuse --listen
127.0.0.1:0` that finds a healthy instance prints that instance's
`{"url","pid"}` line and exits 0. This is opt-in behind `--reuse` and only on
an automatic port (`port == 0`) without `--token-stdin`: Silk's existing
harness starts many independent port-0 hosts concurrently and expects each to
bind its own port, `--token-stdin` is a parent-liveness pipe the process must
own, and an explicit port is always bound as asked. `--weave-node` never reuses;
it always binds its own port and writes its record.

## ONNX Runtime lookup

`ort` is linked with `load-dynamic`. The plugin archive ships the library next
to the binary (or in `lib/` under it). The lookup order is explicit:

1. `ORT_DYLIB_PATH`, when set and non-empty;
2. the binary's own directory (`onnxruntime.dll`, `libonnxruntime.dylib`,
   `libonnxruntime.so*`);
3. `<binary dir>/lib/`;
4. the plugin's install directory (its `bin/`, `lib/`, then the folder itself):
   `WEAVE_PLUGIN_DIR` when Weave sets it, then
   `~/.weave/plugins/opticswolf/embroider/`. Weave runs a copy of the binary
   from another folder, so its own directory need not hold the library.

There is no fallback to the system's search or a pip install: Windows 11 has
an ONNX Runtime 1.17 of its own in `System32`, which `ort` cannot use. To use
another build, such as one for CUDA, name it in `ORT_DYLIB_PATH`.

The library found is asked for its version before anything is served; 1.28 or
newer is needed. Without a usable one the host stops with exit code 3 and says
which file is wrong and what to do. Under Weave the same text is the reason the
plugins dialog gives. `/health` reports the library's version as `ort_version`.

## Flags

Same flags as `silk-onnx-serve`, plus the two plugin modes/flags:

| Flag | Default | Meaning |
|---|---|---|
| `--weave-node` | — | Run as a weave-node 2.0 service child (stdout is the frame protocol) |
| `--listen` | `127.0.0.1:0` | bind address; `--host`/`--port` override its parts. A non-loopback bind prints a warning at startup |
| `--reuse` | off | On an automatic port without `--token-stdin`, join a healthy running host: print its `{url,pid}` line and exit 0 |
| `--model <id>` | none | a model this host serves (repeatable); the kind comes from embroider's registry |
| `--device` | `auto` | `auto`, `cpu`, `cuda` |
| `--precision` | `auto` | `auto`, `fp32`, `fp16`, `int8`, `q8` |
| `--cache-dir`, `--models-dir` | hub default | Hugging Face hub cache |
| `--revision` | tier pin | branch, tag or sha |
| `--dim` | `0` (native) | embed/vision width |
| `--max-length` | the model's | token ceiling |
| `--idle` | `600` | unload an ad-hoc view after this long unused; `0` keeps everything until the process stops. Views opened by `/admin/load` stay until `/admin/unload` |
| `--token-stdin` | off | read the admin bearer token from **one line on stdin** (else `SILK_ONNX_TOKEN`) |
| `-h`, `--help` | — | usage text |
| `-V`, `--version` | — | `embroider-plugin <crate> (embroider 0.17.1)` |

## Exposure

The model wire has no authentication; the admin routes (`/admin/load`,
`/admin/unload`, `/admin/shutdown`) are open to loopback clients when bound to
loopback (any configured token is ignored there so Silk, Brocart and Craie
share one local host), and strictly require the configured bearer token on a
non-loopback bind. A non-loopback `--listen` refuses startup without
`--token-stdin`. A loopback bind refuses requests whose `Host` header is not
a loopback name (DNS rebinding). A bind outside loopback is served as asked
with a startup warning on stderr and in `/health` (`"exposed": true`).

## Tests

```sh
cargo test -p plugin-common
cargo test -p embroider-plugin

# Real weights (ignored: they open ONNX sessions):
export ORT_DYLIB_PATH='<venv>/Lib/site-packages/onnxruntime/capi/onnxruntime.dll'
HF_HUB_OFFLINE=1 cargo test -p embroider-plugin --test live -- --ignored --nocapture
```

`tests/routes.rs` and `tests/harness/mod.rs` are Silk's offline route suite
with only the binary name adjusted (plus the discovery state directory isolated
per spawned host). `tests/discovery.rs` covers record write/stale/reuse, and
`tests/weave_node.rs` covers the weave-node 2.0 handshake, HTTP serving and
clean shutdown on `bye` and closed stdin.

`tests/fixtures/` keeps the sample documents copied from OKFgraph's
`parity/fixtures/` for the parallel bobine converter plugin; embroider's own
tests do not convert documents.
