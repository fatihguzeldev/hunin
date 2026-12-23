from hunin import observe


def measured_work():
    return sum(range(60)) + 7


observe("start", "work", operation="work-1")
checksum = measured_work()
observe("end", "work", operation="work-1")
observe("value", "checksum", checksum, "count")
print(checksum)
