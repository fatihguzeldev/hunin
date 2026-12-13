def run(hunin):
    data = bytes(4096)
    hunin.measure("image.bytes", len(data), "bytes")
    return {"ok": bool(data)}
