globalThis.run = async input => {
  const recorder = createRecorder();
  return recorder.finish(await run(recorder.hunin, input));
};
