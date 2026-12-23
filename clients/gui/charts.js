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

// Analysis supplies the clock, precision and exact track identity. A displayed
// label is never parsed back into a selection.
export function timeline(container, rows, show, select, interval) {
  const tracks = new Map();
  for (const row of rows) {
    const {track, at, bounds, shape, end} = row._timeline;
    const key = json(track);
    if (!tracks.has(key)) tracks.set(key, {scope:track,marks:[],gaps:new Map()});
    const series = tracks.get(key);
    const [lo, hi] = bounds.map(BigInt);
    const upper = end == null ? hi + 1n : BigInt(end);
    const label = at == null ? 'observation bounded by ' + lo + ' and ' + hi : 'observation at ' + at;
    series.marks.push({row, start:lo, end:upper, label, shape, uncertain:lo !== hi});
    const gap = row.sampling_last_gap;
    if (track.time_unit === 'ns' && gap && /^\d+$/.test(gap.after_ns) && /^\d+$/.test(gap.before_ns) &&
        BigInt(gap.after_ns) < BigInt(gap.before_ns)) {
      series.gaps.set(json(gap),gap);
    }
  }
  container.append(element('p', 'independent axes · individual observations on this page · no interpolation. striped marks show timing uncertainty. hatched gaps show missed samples. use the table for overlapping marks.'));
  for (const {scope, marks, gaps} of tracks.values()) {
    const unit = scope.time_unit === 'ticks' ? scope.tick_unit ?? 'native ticks' : 'ns';
    const label = Object.entries(scope).filter(([key]) => key !== 'time_unit').map(([key,v]) =>
      key === '_recording' ? 'recording ' + String(v).slice(0,10) :
      key === '_source' ? v : key === 'clock_id' && v == null ? 'clock unspecified' :
      key + ' ' + (typeof v === 'object' ? json(v) : v)).join(' · ');
    const low = interval ? BigInt(interval[0]) : marks.reduce((n,m) => m.start < n ? m.start : n, marks[0].start);
    const high = interval ? BigInt(interval[1]) : marks.reduce((n,m) => m.end > n ? m.end : n, marks[0].end);
    const from = input(low, 'interval start');
    const to = input(high, 'interval end');
    const axis = element('div', null, 'axis');
    const track = element('div', null, 'track');
    const tools = element('div', null, 'tools');
    const details = element('p');
    let left = low;
    let right = high;
    const render = (start, end) => {
      if (end <= start) return;
      left = start;
      right = end;
      const span = right - left;
      const position = value => 100 * Number(value - left) / Number(span);
      axis.replaceChildren(element('span', left), element('span', right));
      track.replaceChildren();
      const place = (node, begin, finish) => {
        const x = Math.max(0, position(begin));
        node.style.left = 'min(' + x + '%, 100% - 5px)';
        node.style.width = Math.max(0, Math.min(100,position(finish))-x) + '%';
        track.append(node);
      };
      let missed = 0;
      for (const gap of gaps.values()) {
        const begin = BigInt(gap.after_ns);
        const finish = BigInt(gap.before_ns);
        if (finish <= left || begin >= right) continue;
        missed++;
        const title = 'sampling gap after ' + begin + ' and before ' + finish + ' ns · missed ' + gap.missed;
        const band = button('', () => show({track:scope,gap}), 'sampling-gap');
        band.title = title;
        band.setAttribute('aria-label',title);
        place(band,begin,finish);
      }
      let visible = 0;
      for (const m of marks) {
        if (m.end <= left || m.start >= right) continue;
        visible++;
        const mark = button('', () => {
          from.value = m.start;
          to.value = m.end;
          show(m.row);
        }, 'mark ' + m.shape + (m.uncertain ? ' uncertain' : ''));
        mark.title = m.label + ' · ' + m.shape + ' · ' + m.start + ' to ' + m.end + ' (exclusive) ' + unit;
        mark.setAttribute('aria-label',m.label);
        place(mark,m.start,m.end);
      }
      const periods = [...new Set(marks.map(m => m.row.sampling_period_ns).filter(n => n != null))];
      details.textContent = visible + ' of ' + marks.length + ' visible on this page' +
        (periods.length ? ' · requested every ' + periods.join(', ') + ' ns' : '') +
        (missed ? ' · ' + missed + ' reported sampling gap' + (missed === 1 ? '' : 's') : '') +
        (marks.some(m => m.shape === 'incomplete') ? ' · incomplete spans show only known bounds' : '');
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
    container.append(element('h3',label + ' · ' + unit), details, axis, track, tools);
    render(low, high);
  }
}
