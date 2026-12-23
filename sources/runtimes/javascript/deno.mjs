import { Session } from 'node:inspector';
import { createHash } from 'node:crypto';
import { pathToFileURL } from 'node:url';
import { writeFileSync } from 'node:fs';

const output = name => new URL(name, import.meta.url);
if (Deno.permissions.querySync({ name: 'write', path: output('0.cpuprofile') }).state !== 'granted') {
  throw Error('CPU profile output permission unavailable');
}
const session = new Session();
session.connect();
const loaded = scripts(session);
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
    publish(profile, 0, 'deno', Deno.pid, Deno.version.deno, loaded);
  } catch {
    // Missing shutdown data fails the registered profile at collection.
    // An unhandled rejection here would change the application's exit code.
  } finally {
    session.disconnect();
  }
}, { once: true });
