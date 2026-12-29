(function () {
  "use strict";

  const demos = Array.isArray(window.NOVA_DEMOS) ? window.NOVA_DEMOS : [];
  const tabsEl = document.getElementById("demo-tabs");
  const metaEl = document.getElementById("meta-line");
  const sourceTitleEl = document.getElementById("source-title");
  const sourceCodeEl = document.getElementById("source-code");
  const stdoutEl = document.getElementById("stdout-view");
  const stderrEl = document.getElementById("stderr-view");
  const statusPill = document.getElementById("status-pill");
  const metricSize = document.getElementById("metric-size");
  const metricTime = document.getElementById("metric-time");
  const metricExit = document.getElementById("metric-exit");
  const btnRun = document.getElementById("btn-run");
  const btnCopy = document.getElementById("btn-copy");
  const btnClear = document.getElementById("btn-clear");
  const btnDownload = document.getElementById("btn-download");
  const uploadInput = document.getElementById("wasm-upload");

  let activeDemo = null;
  let lastBytes = null;
  let lastFileName = "nova_demo.wasm";

  function formatBytes(n) {
    if (n < 1024) return n + " B";
    return (n / 1024).toFixed(1) + " KiB";
  }

  function setStatus(kind, label) {
    statusPill.className = "pill " + kind;
    statusPill.textContent = label;
  }

  function clearConsole() {
    stdoutEl.textContent = "";
    stderrEl.textContent = "";
    stderrEl.hidden = true;
    metricTime.textContent = "-";
    metricExit.textContent = "-";
    setStatus("pill-idle", "idle");
  }

  async function executeWasmBytes(bytes, label) {
    lastBytes = bytes;
    lastFileName = label.endsWith(".wasm") ? label : label + ".wasm";
    metricSize.textContent = formatBytes(bytes.byteLength);
    stdoutEl.textContent = "";
    stderrEl.textContent = "";
    stderrEl.hidden = true;

    const decoder = new TextDecoder("utf-8", { fatal: false });
    const outChunks = [];
    const errChunks = [];
    let memoryRef = null;

    const imports = {
      wasi_snapshot_preview1: {
        fd_write(fd, iovsPtr, iovsLen, nwrittenPtr) {
          if (!memoryRef) return 8;
          const view = new DataView(memoryRef.buffer);
          const u8 = new Uint8Array(memoryRef.buffer);
          let written = 0;
          for (let i = 0; i < iovsLen; i++) {
            const ptr = view.getUint32(iovsPtr + i * 8, true);
            const len = view.getUint32(iovsPtr + i * 8 + 4, true);
            const slice = u8.subarray(ptr, ptr + len);
            if (fd === 1) {
              outChunks.push(slice.slice());
            } else if (fd === 2) {
              errChunks.push(slice.slice());
            }
            written += len;
          }
          view.setUint32(nwrittenPtr, written, true);
          return 0;
        },
        proc_exit(code) {
          const err = new Error("proc_exit(" + code + ")");
          err.wasiExitCode = code;
          throw err;
        },
      },
    };

    const started = performance.now();
    let exitCode = 0;
    try {
      const mod = await WebAssembly.compile(bytes);
      const inst = await WebAssembly.instantiate(mod, imports);
      memoryRef = inst.exports.memory || null;
      if (typeof inst.exports._start === "function") {
        inst.exports._start();
      } else {
        throw new Error("module does not export _start()");
      }
    } catch (err) {
      if (err && typeof err.wasiExitCode === "number") {
        exitCode = err.wasiExitCode;
      } else {
        exitCode = 1;
        errChunks.push(new TextEncoder().encode((err && err.message ? err.message : String(err)) + "\n"));
      }
    }
    const elapsed = performance.now() - started;

    const concat = (arrs) => {
      const total = arrs.reduce((s, a) => s + a.byteLength, 0);
      const merged = new Uint8Array(total);
      let off = 0;
      for (const a of arrs) {
        merged.set(a, off);
        off += a.byteLength;
      }
      return decoder.decode(merged);
    };

    const stdoutText = concat(outChunks);
    const stderrText = concat(errChunks);
    stdoutEl.textContent = stdoutText;
    if (stderrText.length > 0) {
      stderrEl.textContent = stderrText;
      stderrEl.hidden = false;
    }
    metricTime.textContent = elapsed.toFixed(2) + " ms";
    metricExit.textContent = String(exitCode);
    setStatus(exitCode === 0 ? "pill-ok" : "pill-err", exitCode === 0 ? "exit 0" : "exit " + exitCode);
  }

  async function runActiveDemo() {
    if (!activeDemo) return;
    metaEl.textContent = "Loading " + activeDemo.file + "...";
    try {
      const resp = await fetch(activeDemo.wasm);
      if (!resp.ok) {
        throw new Error("failed to fetch " + activeDemo.wasm + " (HTTP " + resp.status + ")");
      }
      const bytes = new Uint8Array(await resp.arrayBuffer());
      metaEl.textContent = activeDemo.description;
      await executeWasmBytes(bytes, activeDemo.file.replace(/\.nova$/, ".wasm"));
    } catch (err) {
      setStatus("pill-err", "load error");
      stderrEl.textContent = String(err && err.message ? err.message : err) + "\nServe playground/ over HTTP (e.g. python -m http.server).";
      stderrEl.hidden = false;
    }
  }

  function selectDemo(demo) {
    activeDemo = demo;
    for (const btn of tabsEl.querySelectorAll(".demo-tab")) {
      btn.classList.toggle("active", btn.dataset.id === demo.id);
    }
    sourceTitleEl.textContent = demo.file;
    sourceCodeEl.textContent = demo.source;
    metaEl.textContent = demo.description;
    runActiveDemo();
  }

  for (const demo of demos) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "demo-tab";
    btn.dataset.id = demo.id;
    btn.textContent = demo.title;
    btn.addEventListener("click", () => selectDemo(demo));
    tabsEl.appendChild(btn);
  }

  btnRun.addEventListener("click", runActiveDemo);
  btnClear.addEventListener("click", clearConsole);
  btnCopy.addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText(sourceCodeEl.textContent);
      const prev = btnCopy.textContent;
      btnCopy.textContent = "Copied";
      setTimeout(() => { btnCopy.textContent = prev; }, 1200);
    } catch (_) {
      btnCopy.textContent = "Copy failed";
    }
  });
  btnDownload.addEventListener("click", () => {
    if (!lastBytes) return;
    const blob = new Blob([lastBytes], { type: "application/wasm" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = lastFileName;
    a.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  });

  async function runUploadedFile(file) {
    if (!file) return;
    const bytes = new Uint8Array(await file.arrayBuffer());
    sourceTitleEl.textContent = file.name;
    sourceCodeEl.textContent = "// Running uploaded WebAssembly module: " + file.name + " (" + formatBytes(bytes.byteLength) + ")";
    metaEl.textContent = "Local WebAssembly module executed directly in browser.";
    for (const btn of tabsEl.querySelectorAll(".demo-tab")) {
      btn.classList.remove("active");
    }
    await executeWasmBytes(bytes, file.name);
  }

  uploadInput.addEventListener("change", () => runUploadedFile(uploadInput.files[0]));
  document.body.addEventListener("dragover", (e) => {
    e.preventDefault();
    document.body.classList.add("drag-over");
  });
  document.body.addEventListener("dragleave", () => document.body.classList.remove("drag-over"));
  document.body.addEventListener("drop", (e) => {
    e.preventDefault();
    document.body.classList.remove("drag-over");
    if (e.dataTransfer && e.dataTransfer.files && e.dataTransfer.files[0]) {
      runUploadedFile(e.dataTransfer.files[0]);
    }
  });

  if (demos.length > 0) {
    selectDemo(demos[0]);
  }
})();
