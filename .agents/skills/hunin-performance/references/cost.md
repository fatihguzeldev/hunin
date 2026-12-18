# what does one accepted result cost?

recover the resource readings and matching completions in hunin. choose the boundary the decision concerns, such as a device, a host, a reserved pool or a billed account. include preparation, failed attempts, retries, idle time and drain wherever they consume that resource. divide by the number of distinct accepted results. if none succeeded, report the total and failures.

if total spend rose, separate volume, [workload mix](workloads.md), usage per result and price changes. compare equivalent quality, latency and reliability. a cheaper average can come from dropping difficult requests.

## reconcile energy with time

check the meter's domain and interval. avoid adding a component already included in a whole-system reading. for a cumulative energy counter, verify continuity, reset and wrap behavior before differencing. for interval-average power, sum watts times seconds to get joules. instantaneous samples require an integration assumption. check gaps, cadence and short bursts against the duration being measured. CPU seconds alone establish CPU use.

suppose a host draws 80 W for 10 s to finish 100 results. a change draws 110 W for 7 s for the same batch. energy through completion falls from 800 J to 770 J. if the host then idles at 40 W until the next scheduled batch at 10 s, the new total is 890 J. over the full interval, energy rises from 8 to 8.9 J per result. check whether the freed time actually lets the host shut down, idle or serve another batch.

on a shared host, report the measured total separately from any allocation to this workload. a matched idle interval can help estimate incremental energy. check how much the estimate moves with background load and whether the meter resolves that difference.

## apply the billing rule where it acts

price each billable unit using its actual lifetime, minimum and rounding rule. if a worker bills by started minute, reducing its lifetime from 61 s to 59 s saves one billed minute. the same change inside a worker reserved for an hour may save nothing on that reservation. verify when the allocation is released. include storage, data transfer and request charges when the change shifts work there.

keep measured units, tariff date, rates and assumptions about sharing and utilization separate in hunin so the estimate can be repriced. check whether plausible changes in price or utilization reverse the recommendation. if idle capacity dominates, check [sustainable load](throughput.md). if attempts per result rose, locate the [extra work](work.md). report usage in its original units when the billing or energy evidence is missing.
