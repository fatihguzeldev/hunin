<?php
require __DIR__ . '/hunin.php';
function hunin_gate(string $label, string $expected): void {
    fwrite(STDOUT, $label . ' ' . getenv('HUNIN_CONTROL_TOKEN') . "\n");
    fflush(STDOUT);
    if (trim(fgets(STDIN)) !== $expected) throw new RuntimeException('invalid work gate');
}
$huninMonitor = getenv('HUNIN_PHP_MONITOR') ?: '';
if ($huninMonitor !== '') {
    if (!extension_loaded('xdebug') || !function_exists('xdebug_start_function_monitor') ||
        !in_array('develop', xdebug_info('mode'), true)) {
        throw new RuntimeException('PHP call monitoring requires Xdebug develop mode');
    }
    function hunin_monitor_boundary(): void {}
    function hunin_monitor(string $function): array {
        xdebug_start_function_monitor([$function, 'hunin_monitor_boundary']);
        $recorder = new Hunin();
        hunin_monitor_boundary();
        $output = run($recorder);
        hunin_monitor_boundary();
        $batch = $recorder->finish($output);
        xdebug_stop_function_monitor();
        // xdebug buffers one row per hit. drain once and export only the count.
        $rows = xdebug_get_monitored_functions(true);
        // the recorder itself can call the requested function, e.g. hrtime.
        $boundaries = $calls = 0;
        foreach ($rows as $row) {
            if ($row['function'] === 'hunin_monitor_boundary') {
                ++$boundaries;
            } elseif ($row['function'] !== $function) {
                throw new RuntimeException('unexpected Xdebug monitor entry');
            } elseif ($boundaries === 1) {
                ++$calls;
            }
        }
        if ($boundaries !== 2) {
            throw new RuntimeException('Xdebug function monitor was interrupted');
        }
        $json = json_encode(['function'=>$function, 'calls'=>$calls], JSON_THROW_ON_ERROR);
        $file = fopen(__DIR__ . '/monitor.json', 'xb');
        if (fwrite($file, $json) !== strlen($json) || !fclose($file)) exit(1);
        return $batch;
    }
}
hunin_gate('HUNIN_READY', 'HUNIN_GO');
if (isset($argv[2])) require $argv[2];
require $argv[1];
if ($huninMonitor === '') {
    $recorder = new Hunin();
    $result = $recorder->finish(run($recorder));
} else {
    $result = hunin_monitor($huninMonitor);
}
$file = fopen(getenv('HUNIN_SDK_REPORT'), 'xb');
$json = json_encode($result, JSON_THROW_ON_ERROR | JSON_PRESERVE_ZERO_FRACTION | JSON_UNESCAPED_UNICODE | JSON_UNESCAPED_SLASHES);
if (fwrite($file, $json) !== strlen($json) || !fclose($file)) exit(1);
hunin_gate('HUNIN_WORK_COMPLETE', 'HUNIN_EXIT');
