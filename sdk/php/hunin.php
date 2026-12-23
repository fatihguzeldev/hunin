<?php
function hunin_observe(string $kind, string $name, mixed $value=null, string $unit='', string $operation=''): void {
    static $sequence = 0;
    $path = getenv('HUNIN_SDK');
    if (!$path) return;
    $row = compact('kind', 'name', 'value', 'unit', 'operation');
    $row += ['pid'=>getmypid(), 'sequence'=>++$sequence, 'source_ns'=>hrtime(true)];
    $line = json_encode($row, JSON_THROW_ON_ERROR) . "\n";
    if (file_put_contents($path, $line, FILE_APPEND | LOCK_EX) !== strlen($line)) {
        throw new RuntimeException("incomplete Hunin event delivery");
    }
}
