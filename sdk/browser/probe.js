// A multiple of 65536 complete byte patterns leaves the initial sum intact.
// The final 60 bytes add 1770. Keep enough work for the engine sampler.
function checksumLoop() {
  let result = 7;
  for (let i = 0; i < 2 ** 27 + 60; i++) result = (result + (i & 255)) & 65535;
  return result;
}

observe('start', 'work', null, '', 'work-1');
let checksum = checksumLoop();
document.body.textContent = String(checksum);
observe('end', 'work', null, '', 'work-1');
observe('custom', 'batch', { items: 1 }, '', 'work-1', {
  fields: { 'value.items': { unit: 'count', meaning: 'completed items' } },
});
observe('value', 'checksum', checksum, 'count');
