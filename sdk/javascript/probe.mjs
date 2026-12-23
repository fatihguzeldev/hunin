import { observe } from './hunin.mjs';

observe('start', 'work', null, '', 'work-1');
let checksum = 7;
for (let i = 0; i < 60; i++) checksum += i;
observe('end', 'work', null, '', 'work-1');
observe('custom', 'batch', { items: 1 }, '', 'work-1', {
  fields: { 'value.items': { unit: 'count', meaning: 'completed items' } },
});
observe('value', 'checksum', checksum, 'count');
console.log(checksum);
