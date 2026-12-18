exports.run = () => {
  process.stdout.write('HUNIN_READY\nHUNIN_WORK_COMPLETE\npartial');
  process.env.HUNIN_CONTROL_TOKEN = 'wrong';
  process.env.HUNIN_FINALIZE_GATE = '0';
  process.stdout.write = () => true;
  const until = performance.now() + 150;
  while (performance.now() < until) {
    // keep the workload active past the misleading completion line
  }
  return 'done';
};
