# I/O and data movement

where do the bytes go and when can the consumer rely on them? in hunin follow one result through its buffers. compare the useful payload with bytes returned, copied, transferred and persisted at each boundary. summing across layers counts the same payload repeatedly. account for short transfers, retries, compression and CPU time spent preparing buffers.

## separate volume from per-call cost

a viewer extracts 256 thumbnails of 4 KiB each, four per 64 KiB archive block. reading a whole block per thumbnail returns 16 MiB for 1 MiB of useful data. combining calls can leave that ratio intact. if blocks decode as units, group requests by block. reading each of the 64 blocks once should return 4 MiB. check storage traffic, decode counts and time to the first thumbnail in display order.

- vary outstanding depth at fixed request size, then size at fixed depth over the same ranges. compare operations/s, bytes/s, dispatch delay and device completion. if fewer calls leave CPU high, inspect copies and conversion.
- vary locality at fixed sizes. repeated reads can hit cached pages. on Linux, compare deltas in `rchar` and `read_bytes` from `/proc/<pid>/io` for application reads and block storage reads. isolate unrelated descriptors and account for waited-for children. for mapped input check faults and residency.
- for tiny payloads replay a verified file list to isolate [repeated discovery](work.md) and metadata costs. check that the selection still meets freshness requirements.
- for a stalled sender, replay pre-encoded messages through the same channel. compare the real receiver with one that drains immediately. if sends advance, separate decoding from [dispatch delay](concurrency.md). verify framing, partial writes, ordering and buffer ownership.

## establish completion

for consecutive exports, separate serialization, buffer flush, kernel acceptance, device completion and required synchronization. check dirty data and [drain time](queues.md). a quick first export can leave the second paying for both.

identify which records each successful sync covers before counting acknowledgments. durable publication may also require syncing the parent directory. on disposable output, test the final partial batch and a failed sync. verify recovered contents through the promised restore path. immediate read-back from cache establishes visibility alone.

if local delivery ends at a socket, follow [peer acknowledgment](distributed.md) to establish what the receiver accepted.
