<?php
function run(Hunin $hunin): bool {
    $hunin->measure("image.bytes", 4096, "bytes");
    return true;
}
