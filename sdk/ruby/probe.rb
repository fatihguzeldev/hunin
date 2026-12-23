require_relative 'hunin'
Hunin.observe('start', 'work', nil, '', 'work-1')
checksum = (0...60).sum + 7
Hunin.observe('end', 'work', nil, '', 'work-1')
Hunin.observe('custom', 'batch', { items: 1 },
              fields: { 'value.items' => { unit: 'count', meaning: 'completed items' } })
Hunin.observe('value', 'checksum', checksum, 'count')
puts checksum
