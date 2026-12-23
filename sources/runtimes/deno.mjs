import { Session } from 'node:inspector';

const output = new URL('deno.cpuprofile', import.meta.url);
if (Deno.permissions.querySync({ name: 'write', path: output }).state !== 'granted') {
  throw Error('CPU profile output permission unavailable');
}
const session = new Session();
session.connect();
function post(command) {
  return new Promise((resolve, reject) =>
    session.post(command, (error, result) => error ? reject(error) : resolve(result))
  );
}
await post('Profiler.enable');
await post('Profiler.start');
globalThis.addEventListener('beforeunload', async (event) => {
  event.preventDefault();
  try {
    const { profile } = await post('Profiler.stop');
    Deno.writeTextFileSync(output, JSON.stringify(profile), { createNew: true });
  } finally {
    session.disconnect();
  }
}, { once: true });
