export function run(hunin) {
  const bytes = new Uint8Array(4096)
  hunin.measure("image.bytes", bytes.byteLength, "bytes")
  return { ok: bytes.byteLength > 0 }
}
