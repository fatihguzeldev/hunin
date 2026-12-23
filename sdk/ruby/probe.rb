require_relative 'hunin'
Hunin.observe('start', 'work', nil, '', 'work-1')
checksum = (0...60).sum + 7
Hunin.observe('end', 'work', nil, '', 'work-1')
Hunin.observe('value', 'checksum', checksum, 'count')
puts checksum
