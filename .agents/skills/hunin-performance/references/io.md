# where do the bytes go?

pick one useful result and follow its data from producer to consumer. at each boundary record payload bytes, bytes actually transferred, call count, size distribution and CPU spent preparing or consuming buffers. keep retries, framing, compression and duplicate reads visible. adding byte counts across layers counts the same payload repeatedly.

## distinguish excess traffic from per-call cost

suppose a viewer extracts 256 thumbnails of 4 KiB each, four per 64 KiB archive block. reading a whole block per thumbnail returns 16 MiB to deliver 1 MiB. combining calls can reduce syscall overhead while leaving that 16× ratio intact. check whether the format permits independent decoding. if each block must decompress as a unit, group requests to read each of the 64 blocks once. predict 4 MiB returned. check actual storage traffic, redundant decodes and time to the first thumbnail in display order.

- with the same byte ranges and order, vary read size. if calls fall but CPU stays high, inspect copies, conversion and decoding. check actual return lengths and short reads.
- with the same request sizes, vary locality. compare application reads, storage traffic and stalls. on Linux, deltas in [`/proc/<pid>/io`](https://man7.org/linux/man-pages/man5/proc_pid_io.5.html) distinguish bytes returned by read-like calls (`rchar`) from storage reads (`read_bytes` on block-backed filesystems). isolate unrelated descriptors and account for waited-for children. memory-mapped access also needs fault and residency evidence.
- if data volume is tiny, count directory walks, lookups, opens and metadata checks. replay a fixed file list to isolate discovery. verify that the list selects the same files and preserves required freshness.

## test what completion buys

for an exporter, time serialization, application buffer flush, kernel write acceptance and required synchronization separately. watch dirty data and writeback across consecutive exports. a quick first export can leave the next one paying for both.

preserve the existing recovery boundary. on Linux, [syncing a new file](https://man7.org/linux/man-pages/man2/fsync.2.html) alone can leave its directory entry uncommitted. check the parent directory sync when durable publication requires it. for grouped commits, identify exactly which records each successful sync covers. test the last partial batch and a failed sync on disposable output. verify acknowledgments and recovered contents before counting a win.

## follow a handoff across processes

for IPC, replay pre-encoded messages through the same channel and time decoding separately. if sends stall, compare with a receiver that drains identical bytes immediately. a faster sender implicates downstream consumption or scheduling. restore the real receiver and check message framing, partial writes, ordering and buffer ownership before proposing larger batches or shared memory.

for a remote transfer, separate pool checkout, new connection setup, request transmission, first response byte and body consumption. compare reused and fresh connections at fixed payload. match each retry to peer receive and reply events. if client time grows while peer handling holds steady, the remainder can still include proxies, buffering and local dispatch. use transport evidence or another timed boundary before assigning it to the network.
