<?php
if (!function_exists('xdebug_start_function_monitor')) {
    throw new RuntimeException("requires Xdebug function monitoring");
}
array_shift($argv);
$argc--;
$huninName = getenv('HUNIN_FUNCTION');
xdebug_start_function_monitor([$huninName]);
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
xdebug_get_monitored_functions();
$huninStart = hrtime(true);
$huninComplete = false;
try {
    require $argv[0];
    $huninComplete = true;
} finally {
    $huninEnd = hrtime(true);
    $huninEvents = xdebug_get_monitored_functions();
    xdebug_stop_function_monitor();
    $huninReport = [
        'name' => $huninName, 'kind' => 'total', 'unit' => 'calls', 'pid' => getmypid(),
        'value' => count($huninEvents), 'calls' => $huninEvents,
        'complete' => $huninComplete, 'start_source_ns' => $huninStart, 'end_source_ns' => $huninEnd
    ];
    file_put_contents(getenv('HUNIN_STREAM'), json_encode($huninReport, JSON_THROW_ON_ERROR) . "\n", FILE_APPEND);
}
