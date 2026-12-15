import process from 'node:process';

function step(value) {
  return (33 * value + 17) & 65535;
}

export function run(h) {
  let checksum = 11;
  const start = process.hrtime.bigint();
  for (let i = 0; i < STEPS; i++) {
    checksum = step(checksum);
    // dense: h.counter('steps');
  }
  // once: h.counter('steps', STEPS);
  return { checksum, work_ns: Number(process.hrtime.bigint() - start) };
}

// plain: console.log(JSON.stringify(run(null)));
// local: import { createRecorder } from './hunin.mjs';
// local: const recorder = createRecorder();
// local: console.log(JSON.stringify(recorder.finish(run(recorder.hunin))));
