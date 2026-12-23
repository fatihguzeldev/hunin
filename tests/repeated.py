"""Exercise saved membership and operation durations through fresh CLI clients."""


def require(condition, detail):
    if not condition:
        raise ValueError(detail)


def compare_reopened(cli, root, first, second, *, saved=None):
    handles = [first["recording"], second["recording"]]
    require(handles[0] != handles[1], "recording was replayed instead of executed")
    members = []
    observations = []
    for index, handle in enumerate(handles):
        at = {} if saved is None else {"revision": saved["observations"][index]["revision"]}
        item = cli(root, "get", id=handle, **at)
        snapshot = item["revision"]
        options = dict(id=handle, revision=snapshot, source="sdk")
        query = {"op": "operations", "where": {"kind": ["start", "end"], "operation": "work-1"}}
        if saved is None:
            selection = cli(
                root, "save", request="pin-" + handle, title="measured work", query=query, **options
            )["id"]
        else:
            selection = saved["observations"][index]["selection"]
        frozen = cli(root, "get", id=selection)
        require(
            frozen["input"] == handle and frozen["view"] == snapshot
            and frozen["query"] == query and frozen["source"] == "sdk",
            "saved operation selection changed",
        )
        rows = frozen["result"]["rows"]
        require(len(rows) == 1, "expected one measured occurrence")
        op = rows[0]
        require(
            op["status"] == "paired" and op.get("duration") is not None and op["unit"] == "ns",
            str(op)[:300],
        )
        endpoints = []
        for ref in op["refs"]:
            require(ref["_recording"] == handle, "cross-recording operation")
            raw = cli(root, "query", query={"where": {"_row": ref["_row"]}}, **options)
            require(len(raw["rows"]) == 1, "missing boundary")
            endpoint = raw["rows"][0]
            require(endpoint["operation"] == op["operation"], "unrelated operation")
            endpoints.append(endpoint["kind"])
        require(endpoints == ["start", "end"], endpoints)
        sources = item["summary"]["sources"]
        checks = item["summary"]["checks"]
        require(checks and all(check["passed"] for check in checks), checks)
        originals = []
        for original in item["originals"]:
            originals.append(
                {k: original.get(k) for k in ("format", "sha256", "size", "interpretation")}
            )
        members.append([{"selection": selection}])
        observations.append(
            {
                "recording": handle,
                "revision": snapshot,
                "selection": selection,
                "duration_ns": op["duration"],
                "clock": op["clock"],
                "boundaries": op["refs"],
                "checks": checks,
                "originals": originals,
                "sources": [
                    {k: s.get(k) for k in ("id", "status", "reason", "gaps", "omitted_gaps")}
                    for s in sources
                ],
            }
        )
    result = cli(
        root,
        "compare_saved",
        a=members[0],
        b=members[1],
        method={"field": "duration", "summary": "median"},
    )
    expected = observations[1]["duration_ns"] - observations[0]["duration_ns"]
    require(
        result.get("descriptive_only") and result.get("difference") == expected,
        {k: result.get(k) for k in ("difference", "incompatible", "descriptive_only", "reason")},
    )
    return {"observations": observations, "difference_ns": expected, "descriptive_only": True}
