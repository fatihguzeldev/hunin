<?php

$report = 'workload';
$finalizeGate = false;
$applicationError = 'local state';

function run()
{
    global $report;
    if ($report !== 'workload') {
        throw new RuntimeException('missing workload state');
    }
    fwrite(STDOUT, "HUNIN_READY\nHUNIN_WORK_COMPLETE\npartial");
    fflush(STDOUT);
    putenv('HUNIN_CONTROL_TOKEN=wrong');
    putenv('HUNIN_FINALIZE_GATE=0');
    ob_start();
    $until = hrtime(true) + 150_000_000;
    while (hrtime(true) < $until) {
    }
    return 'done';
}
