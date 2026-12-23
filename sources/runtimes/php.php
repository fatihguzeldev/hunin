<?php
if (!function_exists('xdebug_start_function_monitor')) {
    throw new RuntimeException("requires Xdebug function monitoring");
}
array_shift($argv);
$argc--;
$huninName = getenv('HUNIN_FUNCTION');
function __hunin_monitor_probe() {}
if (strcasecmp($huninName, '__hunin_monitor_probe') === 0) {
    throw new RuntimeException('reserved monitor name');
}
xdebug_start_function_monitor([$huninName, '__hunin_monitor_probe']);
$huninDeadline = hrtime(true) + (int)getenv('HUNIN_PREPARATION_MS') * 1000000;
if (file_exists(getenv('HUNIN_GO')) || !($huninGate = fopen(getenv('HUNIN_READY'), 'x'))) {
    throw new RuntimeException("stale recording gate");
}
fwrite($huninGate, PHP_VERSION . ' Xdebug ' . phpversion('xdebug'));
fclose($huninGate);
while (!is_file(getenv('HUNIN_GO')) || file_get_contents(getenv('HUNIN_GO')) !== 'release') {
    clearstatcache();
    if (hrtime(true) >= $huninDeadline || !is_file(getenv('HUNIN_READY'))) {
        throw new RuntimeException("recording gate expired");
    }
    usleep(1000);
}
__hunin_monitor_probe();
if (!in_array('__hunin_monitor_probe', array_column(xdebug_get_monitored_functions(true), 'function'), true)) {
    throw new RuntimeException('inactive Xdebug monitor');
}
$huninBefore = memory_get_usage(false);
$huninStart = hrtime(true);
$huninComplete = false;
try {
    require $argv[0];
    $huninComplete = true;
} finally {
    $huninEnd = hrtime(true);
    $huninAfter = memory_get_usage(false);
    $huninPeak = memory_get_peak_usage(false);
    __hunin_monitor_probe();
    $huninAll = xdebug_get_monitored_functions();
    $huninVerified = false;
    $huninEvents = [];
    foreach ($huninAll as $huninEvent) {
        if ($huninEvent['filename'] === __FILE__) {
            if ($huninEvent['function'] === '__hunin_monitor_probe') {
                $huninVerified = true;
            }
        } elseif ($huninEvent['function'] !== '__hunin_monitor_probe') {
            $huninEvents[] = $huninEvent;
        }
    }
    if ($huninVerified) {
        xdebug_stop_function_monitor();
    }
    $huninReport = [
        'name' => $huninName, 'kind' => 'total', 'unit' => 'calls', 'pid' => getmypid(),
        'value' => count($huninEvents), 'calls' => $huninEvents,
        'complete' => $huninComplete && $huninVerified, 'monitor_active_at_close' => $huninVerified,
        'elapsed_ns' => $huninEnd - $huninStart, 'allocator_before' => $huninBefore,
        'allocator_after' => $huninAfter, 'allocator_process_peak' => $huninPeak,
        'units' => ['elapsed_ns' => 'ns', 'allocator_before' => 'bytes', 'allocator_after' => 'bytes', 'allocator_process_peak' => 'bytes'],
        'start_source_ns' => $huninStart, 'end_source_ns' => $huninEnd
    ];
    file_put_contents(getenv('HUNIN_STREAM'), json_encode($huninReport, JSON_THROW_ON_ERROR) . "\n", FILE_APPEND);
}
