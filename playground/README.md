# Nova Static WASM Playground

A zero-dependency, offline-friendly browser playground for running Nova WebAssembly modules directly via a minimal `wasi_snapshot_preview1.fd_write` shim.

## Architecture Note (Honest Scope)

This playground executes **prebuilt `.wasm` modules** compiled by `nova wasm` (and any local `.wasm` module you open or drag-and-drop into the page). It does **not** ship a full Rust/Nova compiler compiled to WASM inside the browser.

## Run Locally

Serve this directory over HTTP (browsers restrict `fetch()` on `file://` URLs):

```powershell
cd playground
python -m http.server 8080
```

Then open `http://localhost:8080`.

## Add or Rebuild Demos

```powershell
nova wasm demos/hello_ufcs.nova -o demos/hello_ufcs.wasm
```

Click **Open .wasm** (or drag any `.wasm` file onto the browser window) to run your own compiled Nova program client-side with zero network calls.
