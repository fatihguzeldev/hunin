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

  function draw(path) {
    prefix = path;
    back.disabled = path.length === 0;
    plot.replaceChildren();
    detail.replaceChildren();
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
      const rect = button(label, () => {
        show(row);
        const actions = element('div', null, 'tools');
        actions.append(button('focus subtree', () => draw(row.stack)),
          button('callers', () => navigate('callers', row)),
          button('callees', () => navigate('callees', row)));
        detail.replaceChildren(element('p', row.stack.map(frameName).join(' → ')),
          element('strong', 'self ' + row.self + ' · inclusive ' + row.inclusive), actions);
      }, 'frame');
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
}

export function timeline(container, rows, show, select) {
  const tracks = new Map();
  let omitted = 0;
  for (const row of rows) {
    const stamp = row.time_ns ?? row.start_ns ?? row.time ?? row.start;
    if (stamp == null || !/^-?\d+$/.test(stamp)) {
      omitted++;
      continue;
    }
    const scope = [row.clock ?? row.clock_id ?? 'clock unspecified', row.time_ns != null || row.start_ns != null ? 'ns' : 'native ticks', row.target, row._source,
      row.thread ?? row.tid, row.worker, row.epoch, row.task, row.queue, row.kind, row.name].filter(v => v != null);
    const key = json(scope);
    if (!tracks.has(key)) tracks.set(key, []);
    tracks.get(key).push({start:BigInt(stamp), end:BigInt(row.end_ns ?? row.end ?? stamp), row});
  }
  container.append(element('p', 'independent axes · individual observations on this page · no interpolation. use the table for overlapping marks and untimed rows.'));
  if (omitted) container.append(element('p', omitted + ' rows have no integral timestamp', 'warning'));
  for (const [key, marks] of tracks) {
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
        if (m.end < left || m.start >= right) continue;
        const mark = button('', () => {
          from.value = m.start;
          to.value = m.end > m.start ? m.end : m.start + 1n;
          show(m.row);
        }, 'mark');
        mark.title = json(m.row);
        mark.setAttribute('aria-label', 'observation at ' + m.start);
        const begin = Math.max(0, position(m.start - left));
        mark.style.left = 'min(' + begin + '%, 100% - 5px)';
        mark.style.width = Math.min(100 - begin, position(m.end - m.start)) + '%';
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
      select([BigInt(from.value),BigInt(to.value)],marks[0].row);
    });
    tools.append(button('pan left', () => render(left-step(),right-step())),
      button('zoom in', () => render(left+step(),right-step())),
      button('zoom out', () => render(left-step(),right+step())),
      button('pan right', () => render(left+step(),right+step())),
      button('reset', () => render(low,high)), from, to, apply);
    container.append(element('h3', parse(key).join(' · ')), axis, track, tools);
    render(low, high);
  }
}
