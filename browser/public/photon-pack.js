const MAGIC = "PHT1";

/**
 * Parse the uncompressed site pack produced by the browser server.
 *
 * Layout: "PHT1" | u32 manifest length (LE) | JSON manifest | asset bytes.
 * Each manifest entry's offset is relative to the first asset byte.
 */
export function parsePhotonPack(bytes) {
  if (bytes.length < 8) throw new Error("site pack is truncated");
  if (
    bytes[0] !== 0x50 ||
    bytes[1] !== 0x48 ||
    bytes[2] !== 0x54 ||
    bytes[3] !== 0x31
  ) {
    throw new Error(`bad site pack magic: ${Array.from(bytes.slice(0, 4))}`);
  }
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const manifestLength = view.getUint32(4, true);
  const dataStart = 8 + manifestLength;
  if (dataStart > bytes.length) throw new Error("site pack manifest is truncated");
  const manifest = JSON.parse(
    new TextDecoder().decode(bytes.subarray(8, dataStart)),
  );
  if (manifest.version !== 1 || !Array.isArray(manifest.entries)) {
    throw new Error("unsupported site pack manifest");
  }
  const entries = manifest.entries.map((entry) => {
    const start = dataStart + entry.offset;
    const end = start + entry.length;
    if (!entry.path || start < dataStart || end > bytes.length) {
      throw new Error(`invalid site pack entry: ${entry.path || "<unnamed>"}`);
    }
    return { ...entry, bytes: bytes.subarray(start, end) };
  });
  return {
    magic: MAGIC,
    manifest,
    entries,
    byPath: new Map(entries.map((entry) => [entry.path, entry])),
  };
}
