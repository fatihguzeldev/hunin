globalThis.run = async (input, declarations) => {
  const recorder = createRecorder(undefined, declarations);
  return recorder.finish(await run(recorder.hunin, input));
};
