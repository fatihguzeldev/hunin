<?php
function hunin_observe(string $kind, string $name, mixed $value=null, string $unit='', string $operation='',
                       ?array $fields=null, ?array $links=null, ?string $task=null): void {
    static $sequence = 0;
    static $producer;
    $path = getenv('HUNIN_SDK');
    if (!$path) return;
    $row = compact('kind', 'name', 'value', 'unit', 'operation');
    $producer ??= bin2hex(random_bytes(16));
    $row += ['pid'=>getmypid(), 'producer'=>$producer, 'sequence'=>++$sequence,
             'source_ns'=>hrtime(true), 'clock'=>'hrtime'];
    if ($fields !== null) $row['fields'] = (object)$fields;
    if ($links !== null) $row['links'] = $links;
    if ($task !== null) $row['task'] = $task;
    $line = json_encode($row, JSON_THROW_ON_ERROR) . "\n";
    if (file_put_contents($path, $line, FILE_APPEND | LOCK_EX) !== strlen($line)) {
        throw new RuntimeException("incomplete Hunin event delivery");
    }
}
