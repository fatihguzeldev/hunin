import { createRecorder } from './hunin.mjs';
import { pathToFileURL } from 'node:url';
import { createInterface } from 'node:readline';
import { writeFileSync } from 'node:fs';
import process from 'node:process';

const [probe, report, option, bootstrap] = process.argv.slice(2);
const input = createInterface({input: process.stdin});
const commands = input[Symbol.asyncIterator]();
const write = process.stdout.write.bind(process.stdout);
async function gate(label, expected) {
  write(label + ' ' + process.env.HUNIN_CONTROL_TOKEN + '\n');
  const {value} = await commands.next();
  if (value !== expected) throw new Error('invalid work gate');
}
try {
  await gate('HUNIN_READY', 'HUNIN_GO');
  if (option === '--bootstrap') await import(pathToFileURL(bootstrap).href);
  const { run } = await import(pathToFileURL(probe).href);
  const recorder = createRecorder(undefined, process.env.HUNIN_RECORDS);
  const result = recorder.finish(await run(recorder.hunin));
  writeFileSync(report, JSON.stringify(result), { flag: 'wx', mode: 0o600 });
  await gate('HUNIN_WORK_COMPLETE', 'HUNIN_EXIT');
} finally {
  input.close();
  process.stdin.pause();
}
