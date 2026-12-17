const { pathToFileURL } = require('node:url');
exports.run = async () => {
  const { createRecorder } = await import('./hunin.mjs');
  const { run } = await import(pathToFileURL(process.env.HUNIN_PROBE_PATH).href);
  const recorder = createRecorder(undefined, process.env.HUNIN_RECORDS);
  return recorder.finish(await run(recorder.hunin));
};
