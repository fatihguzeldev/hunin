from hunin import observe


def measured_work():
    return sum(range(60)) + 7


observe("start", "work", operation="work-1")
checksum = measured_work()
observe("end", "work", operation="work-1")
observe(
    "custom",
    "batch",
    {"items": 1},
    fields={"value.items": {"unit": "count", "meaning": "completed items"}},
)
observe("value", "checksum", checksum, "count")
print(checksum)
