<?php
declare(strict_types=1);

function huninWriteReport(string $path, array $data): void
{
    $encoded = json_encode(
        $data,
        JSON_THROW_ON_ERROR | JSON_PRESERVE_ZERO_FRACTION | JSON_UNESCAPED_UNICODE | JSON_UNESCAPED_SLASHES
    );
    $stream = fopen($path, 'x');
    if ($stream === false) {
        throw new RuntimeException('cannot create prepared report');
    }
    try {
        if (fwrite($stream, $encoded) !== strlen($encoded) || !fflush($stream) || !fsync($stream)) {
            throw new RuntimeException('cannot persist prepared report');
        }
    } finally {
        fclose($stream);
    }
}

// keep helper state prefixed. the workload needs file scope for its own globals.
$_huninControlToken = getenv('HUNIN_CONTROL_TOKEN');
if (!$_huninControlToken) throw new RuntimeException('missing launch token');
$_huninFinalizeGate = getenv('HUNIN_FINALIZE_GATE') === '1';
$_huninControlOutput = STDOUT;
$_huninControlLine = static function (string $label) use ($_huninControlToken, $_huninControlOutput): void {
    $line = $label . ' ' . $_huninControlToken . "\n";
    if (fwrite($_huninControlOutput, $line) !== strlen($line) || !fflush($_huninControlOutput)) {
        throw new RuntimeException('cannot write prepared control marker');
    }
};

if (getenv('HUNIN_CONTROL_PROTOCOL') === 'nonce-start-lines') {
    $_huninControlLine('HUNIN_STARTED');
}
[, $_huninWorkload, $_huninProfile, $_huninReport] = $argv;
if (!extension_loaded('xdebug') || phpversion('xdebug') !== '3.5.3') {
    throw new RuntimeException('xdebug 3.5.3 must be explicitly loaded');
}
$_huninActualProfile = xdebug_get_profiler_filename();
if (!is_string($_huninActualProfile) || realpath($_huninActualProfile) !== realpath($_huninProfile)) {
    throw new RuntimeException('active xdebug output differs from the prepared project path');
}
$_huninSdkProbe = ($argv[4] ?? null) === '--sdk-v1';
if ($_huninSdkProbe) {
    require __DIR__ . '/hunin.php';
}
$_huninOutcome = 'stopped_before_work';
$_huninOutput = null;
$_huninApplicationError = null;
$_huninWorkStart = null;
$_huninWorkEnd = null;
$_huninControlLine('HUNIN_READY');
$_huninCommand = rtrim((string) fgets(STDIN), "\r\n");
try {
    if ($_huninCommand === 'HUNIN_GO') {
        $_huninWorkStart = hrtime(true);
        require $_huninWorkload;
        if (!function_exists('run')) {
            throw new RuntimeException('prepared php fixture must expose run()');
        }
        if ($_huninSdkProbe) {
            $_huninRecorder = new Hunin();
            $_huninOutput = $_huninRecorder->finish(run($_huninRecorder));
        } else {
            $_huninOutput = run();
        }
        $_huninOutcome = 'completed';
    } elseif ($_huninCommand !== 'HUNIN_STOP' && $_huninCommand !== '') {
        throw new RuntimeException('invalid prepared-work gate command');
    }
} catch (Throwable $_huninError) {
    $_huninOutcome = 'application_failed';
    $_huninApplicationError = (string) $_huninError;
} finally {
    if ($_huninWorkStart !== null) {
        $_huninWorkEnd = hrtime(true);
    }
}

huninWriteReport($_huninReport, [
    'outcome' => $_huninOutcome,
    'output' => $_huninOutput,
    'application_error' => $_huninApplicationError,
    'runtime' => ['php' => PHP_VERSION, 'xdebug' => phpversion('xdebug'), 'pid' => getmypid()],
    'profile_path' => $_huninActualProfile, 'helper_clock' => 'hrtime(true)',
    'work_start_ns' => $_huninWorkStart, 'work_end_ns' => $_huninWorkEnd,
    'coverage' => 'startup through process shutdown; profile finalizes only at owned exit',
]);
if ($_huninFinalizeGate) {
    $_huninControlLine('HUNIN_WORK_COMPLETE');
    $_huninFinish = rtrim((string) fgets(STDIN), "\r\n");
    if (!in_array($_huninFinish, ['HUNIN_EXIT', 'HUNIN_STOP', ''], true)) {
        throw new RuntimeException('invalid finalize gate command');
    }
}
exit($_huninApplicationError === null ? 0 : 1);
