<?php
require __DIR__ . '/hunin.php';
function hunin_gate(string $label, string $expected): void {
    fwrite(STDOUT, $label . ' ' . getenv('HUNIN_CONTROL_TOKEN') . "\n");
    fflush(STDOUT);
    if (trim(fgets(STDIN)) !== $expected) throw new RuntimeException('invalid work gate');
}
hunin_gate('HUNIN_READY', 'HUNIN_GO');
require $argv[1];
$recorder = new Hunin();
$result = $recorder->finish(run($recorder));
$file = fopen(getenv('HUNIN_SDK_REPORT'), 'xb');
$json = json_encode($result, JSON_THROW_ON_ERROR);
if (fwrite($file, $json) !== strlen($json) || !fclose($file)) exit(1);
hunin_gate('HUNIN_WORK_COMPLETE', 'HUNIN_EXIT');
