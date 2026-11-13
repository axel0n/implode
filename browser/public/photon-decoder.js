let decoderPromise;

async function loadDecoder() {
  if (!decoderPromise) {
    decoderPromise = (async () => {
      const response = await fetch("/implode_wasm.wasm", { cache: "force-cache" });
      if (!response.ok) throw new Error(`could not load WASM: HTTP ${response.status}`);
      const bytes = await response.arrayBuffer();
      const module = await WebAssembly.compile(bytes);
      const instance = await WebAssembly.instantiate(module, {});
      return instance.exports;
    })();
  }
  return decoderPromise;
}

export async function decodePhoton(bytes) {
  const wasm = await loadDecoder();
  const pointer = wasm.alloc(bytes.length);
  try {
    new Uint8Array(wasm.memory.buffer).set(bytes, pointer);
    const length = wasm.decompress(pointer, bytes.length);
    if (!length) {
      const message = new Uint8Array(
        wasm.memory.buffer,
        wasm.error_ptr(),
        wasm.error_len(),
      );
      throw new Error(new TextDecoder().decode(message) || "decoder failed");
    }
    return new Uint8Array(wasm.memory.buffer, wasm.output_ptr(), length).slice();
  } finally {
    wasm.dealloc(pointer, bytes.length);
  }
}
