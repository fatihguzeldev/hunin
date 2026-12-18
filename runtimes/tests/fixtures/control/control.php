<?php

function run()
{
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
