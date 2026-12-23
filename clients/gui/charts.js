export function element(tag, text, className = '') {
  const node = document.createElement(tag);
  if (text != null) node.textContent = text;
  node.className = className;
  return node;
}

export function button(label, action, className) {
  const node = element('button', label, className);
  node.type = 'button';
  node.onclick = action;
  return node;
}

// Modern engines expose the original JSON lexeme even if Number has already rounded it.
export function parse(text) {
  return JSON.parse(text, (_, value, context) => {
    if (typeof value !== 'number' || !Number.isInteger(value) || Number.isSafeInteger(value)) return value;
    if (!context?.source || !JSON.rawJSON) throw Error('update this browser to inspect exact large integers');
    return /^-?\d+$/.test(context.source) ? BigInt(context.source) : value;
  });
}

export function json(value, pretty = false) {
  return JSON.stringify(value, (_, v) => typeof v === 'bigint' ? JSON.rawJSON(String(v)) : v, pretty ? 2 : 0);
}

function input(value, label) {
  const box = element('input');
  box.value = value;
  box.placeholder = label;
  box.setAttribute('aria-label', label);
  return box;
}

export function frameName(frame) {
  return typeof frame === 'string' ? frame : frame?.name ?? frame?.id ?? 'unresolved';
}

// Only place the rectangles. The analysis result already includes weights for each prefix.
export function flame(container, rows, total, show, navigate) {
  if (!(total > 0) || !rows.length) {
    container.append(element('p', 'no positive stack weight in this view'));
    return;
  }
  const search = input('', 'find a frame');
  const tools = element('div', null, 'tools');
  const plot = element('div');
  const detail = element('div');
  const back = button('up one frame', () => draw(prefix.slice(0, -1)));
  tools.append(search, back, button('reset', () => draw([])));
  container.append(element('p', 'width shows inclusive path weight. horizontal position has no time meaning. select a frame to inspect or focus.'), tools, plot, detail);
  let prefix = [];

  function choose(row) {
    show(row);
    const actions = element('div', null, 'tools');
    actions.append(button('focus subtree', () => draw(row.stack)),
      button('filter this path', () => navigate({op:'paths',path:row.stack})),
      button('callers', () => navigate({op:'callers',frame:row.frame})),
      button('callees', () => navigate({op:'callees',frame:row.frame})));
    detail.replaceChildren(element('p', row.stack.map(frameName).join(' → ')),
      element('strong', 'self ' + row.self + ' · inclusive ' + row.inclusive), actions);
  }

  function draw(path) {
    prefix = path;
    back.disabled = path.length === 0;
    plot.replaceChildren();
    detail.replaceChildren();
    if (path.length) detail.append(element('p','focused on ' + path.map(frameName).join(' → ') +
      ' · zoom only. filter this path to change what is saved.'),
      button('filter this path',() => navigate({op:'paths',path})));
    const levels = [];
    const nodes = new Map();
    const ordered = rows.filter(r => r.stack?.length && json(r.stack.slice(0, path.length)) === json(path))
      .sort((a,b) => a.stack.length - b.stack.length);
    const scale = path.length ? ordered[0].inclusive : total;
    const root = {next: 0};
    let missing = false;
    for (const row of ordered) {
      const d = row.stack.length - Math.max(1, path.length);
      const parent = d === 0 ? root : nodes.get(json(row.stack.slice(0, -1)));
      if (!parent) {
        missing = true;
        continue;
      }
      const left = parent.next;
      const width = Number(row.inclusive) / Number(scale);
      if (!(width > 0)) continue;
      parent.next += width;
      nodes.set(json(row.stack), {next:left});
      if (!levels[d]) {
        levels[d] = element('div', null, 'track');
        plot.prepend(levels[d]);
      }
      const label = frameName(row.stack.at(-1));
      const rect = button(label, () => choose(row), 'frame');
      rect.title = row.stack.map(frameName).join(' → ') + ' · inclusive ' + row.inclusive + ' · self ' + row.self;
      rect.setAttribute('aria-label', rect.title);
      rect.style.left = (left * 100) + '%';
      rect.style.width = (width * 100) + '%';
      levels[d].append(rect);
    }
    if (missing) plot.append(element('p', 'some paths have ancestors on another page. use the path table or narrow the selection.', 'warning'));
    search.oninput();
  }
  search.oninput = () => {
    for (const rect of plot.querySelectorAll('.frame')) {
      rect.classList.toggle('match', search.value !== '' && rect.textContent.toLowerCase().includes(search.value.toLowerCase()));
    }
  };
  draw([]);
  return choose;
}

// Keep field names in the key. A queue id and worker id can have the same value.
const trackFields = ['_recording','_source','_generation','clock','clock_id','epoch',
  'execution','replay','clock_origin_ns','queue_id','target','pid','thread','tid','worker','producer','task','device','context','stream','pass','queue','kind','name'];

export function timeline(container, rows, show, select) {
  const tracks = new Map();
  let omitted = 0;
  for (const row of rows) {
    const field = ['time_ns','start_ns','time','start','source_ns','unix_ns','unix_ms'].find(k => row[k] != null);
    const ticks = field === 'time' || field === 'start';
    const end = ticks ? row.end : row.end_ns;
    if (!field || !/^-?\d+$/.test(row[field]) || (end != null && !/^-?\d+$/.test(end)) ||
        (ticks ? row.end_ns : row.end) != null) {
      omitted++;
      continue;
    }
    const start = BigInt(row[field]) * (field === 'unix_ms' ? 1000000n : 1n);
    if (end != null && BigInt(end) < start) {
      omitted++;
      continue;
    }
    const scope = Object.fromEntries(trackFields.filter(k => row[k] != null).map(k => [k,row[k]]));
    if (scope.clock == null && scope.clock_id == null) {
      if (field.startsWith('unix_')) scope.clock_id = 'unix';
      if (field === 'source_ns') scope.clock_id = 'producer-local';
    }
    const unit = ticks ? row.tick_unit ?? 'native ticks' : 'ns';
    const key = json({scope,unit});
    if (!tracks.has(key)) tracks.set(key, []);
    tracks.get(key).push({start, end:BigInt(end ?? start), row});
  }
  container.append(element('p', 'independent axes · individual observations on this page · no interpolation. use the table for overlapping marks and untimed rows.'));
  if (omitted) container.append(element('p', omitted + ' rows have missing or incompatible timestamps', 'warning'));
  for (const [key, marks] of tracks) {
    const {scope,unit} = parse(key);
    const label = Object.entries(scope).filter(([k]) => k !== '_generation').map(([k,v]) =>
      k === '_recording' ? 'recording ' + String(v).slice(0,10) :
      k === '_source' ? v : k + ' ' + (typeof v === 'object' ? json(v) : v)).join(' · ');
    const low = marks.reduce((n, m) => m.start < n ? m.start : n, marks[0].start);
    const high = marks.reduce((n, m) => m.end > n ? m.end : n, marks[0].end) + 1n;
    const from = input(low, 'interval start');
    const to = input(high, 'interval end');
    const axis = element('div', null, 'axis');
    const track = element('div', null, 'track');
    const tools = element('div', null, 'tools');
    let left = low;
    let right = high;
    const render = (start, end) => {
      if (end <= start) return;
      left = start;
      right = end;
      const span = right - left;
      const position = value => 100 * Number(value) / Number(span);
      axis.replaceChildren(element('span', left), element('span', right));
      track.replaceChildren();
      for (const m of marks) {
        if (m.end < left || m.start >= right || (m.end === left && m.start < m.end)) continue;
        const mark = button('', () => {
          from.value = m.start;
          to.value = m.end > m.start ? m.end : m.start + 1n;
          show(m.row);
        }, 'mark');
        mark.title = json(m.row);
        mark.setAttribute('aria-label', 'observation at ' + m.start);
        const begin = Math.max(0, position(m.start - left));
        mark.style.left = 'min(' + begin + '%, 100% - 5px)';
        mark.style.width = Math.max(0, Math.min(100,position(m.end-left))-begin) + '%';
        track.append(mark);
      }
    };
    const step = () => (right - left) / 4n || 1n;
    const apply = button('inspect interval', () => {
      if (!/^-?\d+$/.test(from.value) || !/^-?\d+$/.test(to.value) || BigInt(to.value) <= BigInt(from.value)) {
        from.setCustomValidity('enter increasing integer bounds');
        from.reportValidity();
        return;
      }
      from.setCustomValidity('');
      select([BigInt(from.value),BigInt(to.value)],scope);
    });
    tools.append(button('pan left', () => render(left-step(),right-step())),
      button('zoom in', () => render(left+step(),right-step())),
      button('zoom out', () => render(left-step(),right+step())),
      button('pan right', () => render(left+step(),right+step())),
      button('reset', () => render(low,high)), from, to, apply);
    container.append(element('h3', label + ' · ' + unit + (scope.clock || scope.clock_id ? '' : ' · clock unspecified')), axis, track, tools);
    render(low, high);
  }
}
