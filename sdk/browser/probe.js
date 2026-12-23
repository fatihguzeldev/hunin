observe('start', 'work', null, '', 'work-1');
let checksum = 7;
for (let i = 0; i < 60; i++) checksum += i;
document.body.textContent = String(checksum);
observe('end', 'work', null, '', 'work-1');
observe('value', 'checksum', checksum, 'count');
