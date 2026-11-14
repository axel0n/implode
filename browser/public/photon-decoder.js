let decoderPromise;
let decoderLoadMs = 0;

export function photonDecoderLoadMs() {
  return decoderLoadMs;
}

async function loadDecoder() {
  if (!decoderPromise) {
    decoderPromise = (async () => {
      const started = performance.now();
      const response = await fetch("/implode_wasm.wasm?v=4", { cache: "force-cache" });
      if (!response.ok) throw new Error(`could not load WASM: HTTP ${response.status}`);
      let instance;
      try {
        ({ instance } = await WebAssembly.instantiateStreaming(response.clone(), {}));
      } catch {
        const bytes = await response.arrayBuffer();
        instance = await WebAssembly.instantiate(bytes, {});
      }
      decoderLoadMs = performance.now() - started;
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

export async function decodeCm(bytes) {
  const wasm = await loadDecoder();
  const pointer = wasm.alloc(bytes.length);
  try {
    new Uint8Array(wasm.memory.buffer).set(bytes, pointer);
    const length = wasm.cm_decompress(pointer, bytes.length);
    if (!length) {
      const message = new Uint8Array(
        wasm.memory.buffer,
        wasm.error_ptr(),
        wasm.error_len(),
      );
      throw new Error(new TextDecoder().decode(message) || "CM decoder failed");
    }
    return new Uint8Array(wasm.memory.buffer, wasm.output_ptr(), length).slice();
  } finally {
    wasm.dealloc(pointer, bytes.length);
  }
}
