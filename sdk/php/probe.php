<?php
require __DIR__ . '/hunin.php';
hunin_observe('start', 'work', null, '', 'work-1');
$checksum = array_sum(range(0, 59)) + 7;
hunin_observe('end', 'work', null, '', 'work-1');
hunin_observe('custom', 'batch', ['items'=>1],
              fields:['value.items'=>['unit'=>'count', 'meaning'=>'completed items']]);
hunin_observe('value', 'checksum', $checksum, 'count');
echo $checksum, "\n";
