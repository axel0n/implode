import { decodeCm } from "/photon-decoder.js";

self.onmessage = async (event) => {
  const { index, url } = event.data;
  try {
    const response = await fetch(url, { cache: "no-store" });
    if (!response.ok) throw new Error("block fetch failed: HTTP " + response.status);
    const payload = new Uint8Array(await response.arrayBuffer());
    const decoded = await decodeCm(payload);
    self.postMessage({ index, bytes: decoded.buffer }, [decoded.buffer]);
  } catch (error) {
    self.postMessage({ index, error: error.message || String(error) });
  }
};
