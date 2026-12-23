<?php
array_shift($argv);
$argc--;
$_SERVER['argv'] = $argv;
$_SERVER['argc'] = $argc;
$huninName = getenv('HUNIN_FUNCTION');
function __hunin_monitor_probe() {}
if (strcasecmp($huninName, '__hunin_monitor_probe') === 0) {
    throw new RuntimeException('reserved monitor name');
}
$huninDeadline = hrtime(true) + (int)getenv('HUNIN_PREPARATION_MS') * 1000000;
$huninGate = static function ($message) use ($huninDeadline) {
    if (file_exists(getenv('HUNIN_GO')) || !($flag = fopen(getenv('HUNIN_READY'), 'x'))) {
        throw new RuntimeException("stale recording gate");
    }
    if (fwrite($flag, $message) !== strlen($message) || !fclose($flag)) {
        throw new RuntimeException("cannot report readiness");
    }
    while (hrtime(true) < $huninDeadline) {
        clearstatcache();
        if (!is_file(getenv('HUNIN_READY'))) break;
        if (is_file(getenv('HUNIN_GO')) && file_get_contents(getenv('HUNIN_GO')) === 'release') return;
        usleep(1000);
    }
    throw new RuntimeException("recording gate expired");
};
if (!function_exists('xdebug_start_function_monitor') ||
    !function_exists('xdebug_info') || !in_array('develop', xdebug_info('mode'), true)) {
    if (getenv('HUNIN_OPTIONAL') !== 'php.calls') {
        throw new RuntimeException('inactive Xdebug monitor');
    }
    $huninGate("!php.calls inactive Xdebug monitor\n");
    require $argv[0];
    return;
}
xdebug_start_function_monitor([$huninName, '__hunin_monitor_probe']);
// Leave the opening marker in Xdebug's log. A second successful probe
// alone cannot detect a target that cleared the log during measurement.
__hunin_monitor_probe();
if (!in_array('__hunin_monitor_probe', array_column(xdebug_get_monitored_functions(false), 'function'), true)) {
    throw new RuntimeException('inactive Xdebug monitor');
}
$huninGate(PHP_VERSION . ' Xdebug ' . phpversion('xdebug'));
$huninOwner = getmypid();
$huninSink = getenv('HUNIN_STREAM');
$huninFinish = static function ($complete = false) use (
    $huninOwner, $huninSink, $huninName, &$huninStart, &$huninBefore
) {
    static $closed = false;
    if ($closed || getmypid() !== $huninOwner) return;
    $end = hrtime(true);
    $after = memory_get_usage(false);
    $peak = memory_get_peak_usage(false);
    $closed = true;
    $closingLine = __LINE__ + 1;
    __hunin_monitor_probe();
    $events = [];
    $markers = 0;
    $unexpected = 0;
    $closedMarker = false;
    foreach (xdebug_get_monitored_functions(false) as $event) {
        if ($event['filename'] === __FILE__) {
            if ($event['function'] === '__hunin_monitor_probe') {
                $markers++;
                $closedMarker = $event['lineno'] === $closingLine;
            }
        } elseif ($event['function'] === $huninName) {
            $events[] = $event;
        } elseif ($event['function'] !== '__hunin_monitor_probe') {
            $unexpected++;
        }
    }
    $intact = $markers === 2 && $closedMarker && $unexpected === 0;
    if ($intact) xdebug_stop_function_monitor();
    $report = [
        'name' => $huninName, 'kind' => 'total', 'unit' => 'calls', 'pid' => $huninOwner,
        'value' => count($events), 'calls' => $events,
        'complete' => $complete && $intact, 'monitor_active_at_close' => $closedMarker,
        'unexpected_entries' => $unexpected, 'monitor_markers' => $markers, 'script_returned' => $complete,
        'elapsed_ns' => $end - $huninStart, 'allocator_before' => $huninBefore,
        'allocator_after' => $after, 'allocator_process_peak' => $peak,
        'units' => ['elapsed_ns' => 'ns', 'allocator_before' => 'bytes', 'allocator_after' => 'bytes', 'allocator_process_peak' => 'bytes'],
        'start_source_ns' => $huninStart, 'end_source_ns' => $end,
        'clock' => 'hrtime', 'allocator' => 'Zend memory_get_usage(false), process peak includes setup',
    ];
    file_put_contents($huninSink, json_encode($report, JSON_THROW_ON_ERROR) . "\n", FILE_APPEND);
};
// PHP's exit() can bypass finally. Preserve a partial interval if shutdown
// callbacks still run. The owner check excludes inherited callbacks in forks.
register_shutdown_function($huninFinish);
$huninBefore = memory_get_usage(false);
$huninStart = hrtime(true);
$huninComplete = false;
try {
    require $argv[0];
    $huninComplete = true;
} finally {
    $huninFinish($huninComplete);
}
