<?php
function step(int $value): int {
    return (33 * $value + 17) & 65535;
}

function run($h): array {
    $checksum = 11;
    $start = hrtime(true);
    for ($i = 0; $i < STEPS; $i++) {
        $checksum = step($checksum);
        // dense: $h->counter('steps');
    }
    // once: $h->counter('steps', STEPS);
    return ['checksum' => $checksum, 'work_ns' => hrtime(true) - $start];
}

// plain: echo json_encode(run(null), JSON_THROW_ON_ERROR);
// local: require __DIR__ . '/hunin.php';
// local: $recorder = new Hunin();
// local: echo json_encode($recorder->finish(run($recorder)), JSON_THROW_ON_ERROR);
