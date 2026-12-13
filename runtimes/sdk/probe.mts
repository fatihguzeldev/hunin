import type { Hunin } from "./hunin.mjs"

export function run(hunin: Hunin) {
  const bytes = new Uint8Array(4096)
  hunin.measure("image.bytes", bytes.byteLength, "bytes")
  return { ok: bytes.byteLength > 0 }
}
