"use strict";
globalThis.ticks = 1;
function mainWorldBusy() {
    const until = performance.now() + 12;
    while (performance.now() < until) { }
    globalThis.ticks++;
}
setInterval(mainWorldBusy, 20);
//# sourceMappingURL=main.js.map