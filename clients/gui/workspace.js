import { button, element, flame, frameName, json, parse, timeline } from './charts.js';

const $ = id => document.getElementById(id);
const token = location.hash.slice(1) || sessionStorage.getItem('hunin');
if (location.hash) {
  history.replaceState(null, '', '/');
  sessionStorage.setItem('hunin', token);
}
let project, projectPath, catalog, subject, selection, page, latest;
let browsing = 0;
let reading = false;
const stack = [];
const active = item => ['active', 'accepted', 'running', 'pending'].includes(item?.status);
const short = value => String(value ?? '').slice(0, 10);
const nameOf = item => item.title ?? item.plan?.argv?.[0] ?? item.kind ?? item.id;
const show = (id, value) => { $(id).textContent = json(value, true); };
const hide = (id, value) => { $(id).hidden = value; };

function notify(text = '', error = false) {
  $('notice').textContent = text;
  $('notice').classList.toggle('error', error);
  hide('notice', !text);
}

async function api(operation, input = {}) {
  const response = await fetch('/api', {
    method:'POST',
    headers:{'Content-Type':'application/json',Authorization:'Bearer ' + token},
    body:json({operation,input:{...input,project}})
  });
  if (response.status === 403) throw Error('reopen the private link printed by hunin gui');
  const result = parse(await response.text());
  if (!response.ok) throw Error(result.error);
  return result;
}

function link(name, onClick, description) {
  const item = button(name, onClick);
  if (description) item.append(element('small',description));
  return item;
}

function navigation(status) {
  const nav = $('history');
  const focused = nav.contains(document.activeElement) && document.activeElement.dataset.id;
  nav.replaceChildren();
  let empty = true;
  for (const group of ['recordings','investigations','selections','experiments','controls']) {
    const items = status[group] ?? [];
    if (!items.length) continue;
    empty = false;
    nav.append(element('h3',group));
    for (const item of items) {
      const entry = link(nameOf(item), () => openItem(item.id,frozenPage),
        [item.status,short(item.id)].filter(Boolean).join(' · '));
      entry.dataset.id = item.id;
      entry.setAttribute('aria-current',String(item.id === subject?.id));
      nav.append(entry);
      if (item.id === focused) entry.focus({preventScroll:true});
    }
  }
  if (empty) nav.append(element('p', 'no matching work at this revision'));
  if (status.next_offset != null) nav.append(button('more results', () => refresh(status.next_offset, status.revision)));
  if (frozenPage) nav.append(button('first page', () => refresh()));
}

let search = '';
let frozenPage;
async function refresh(offset,revision) {
  if (reading) return;
  reading = true;
  try {
    const status = await api('status', {search:search || undefined,offset,revision});
    project = status.project;
    if (!revision) latest = status;
    frozenPage = revision;
    $('project').textContent = projectPath + ' · ' + short(project);
    $('latest').textContent = (revision ? 'history ' : 'latest ') + short(status.revision);
    navigation(status);
    if (!subject && !selection && !page) {
      $('title').textContent = 'project overview';
      $('actions').replaceChildren(button('discover capabilities', () => execute('discover',{})),
        button('inspect a file', () => edit('inspect')),button('sdk guidance', () => edit('sdk')));
      show('evidence',status.space ?? status);
      table(Object.entries(status).flatMap(([group,items]) => Array.isArray(items) ? items.map(item =>
        ({group,id:item.id,title:nameOf(item),status:item.status,version:item.version})) : []), r => openItem(r.id));
      show('raw',status);
    }
    if ($('follow').checked && selection && selection.revision !== status.revision && !revision) {
      const previous = selection;
      const turn = browsing;
      const input = {...previous,revision:status.revision,cursor:undefined};
      const update = await api('query',input);
      if (turn === browsing && $('follow').checked && $('monitor').checked) {
        const old = page.result?.included;
        renderQuery(input,update);
        $('summary').prepend(element('p','updated from ' + short(previous.revision) + ' · previously included ' + old));
      }
    }
    if (subject && active(subject) && $('monitor').checked) {
      const id = subject.id;
      const item = await api('get',{id});
      if (subject?.id !== id) return;
      const changed = item.status !== subject.status;
      subject = item;
      if (changed) {
        actions(item);
        $('title').textContent = nameOf(item) + ' · ' + item.status;
        if (!selection) evidence(item);
      }
      if (active(item) && item.plan?.rolling) {
        const metrics = await api('monitor',{id});
        if (subject?.id === id) {
          $('live').replaceChildren(element('p','live reading received ' + new Date().toLocaleTimeString()),
            element('pre',json(metrics,true)));
        }
      } else {
        $('live').textContent = 'latest status · ' + item.status + ' · evidence below stays at the selected revision';
      }
    }
  } catch (error) {
    notify(error.message,true);
    if (!project && catalog) $('actions').replaceChildren(button('create project',() => edit('init')));
  } finally {
    reading = false;
  }
}

function actions(item) {
  const bar = $('actions');
  bar.replaceChildren(button('copy citation', () => copy({id:item.id,revision:item.version,project})),
    button('history', () => execute('history',{id:item.id})),
    button('review removal', () => execute('remove_preview',{id:item.id})));
  if (item.kind === 'investigation') {
    const {id,title,links,notes,entries,version} = item;
    bar.append(button('edit investigation', () => edit('investigate',{id,title,links,notes,entries,expected_version:version})));
  } else {
    bar.append(button('link to a question', () => edit('investigate',{links:[item.id]})));
  }
  if (item.kind === 'experiment' && active(item)) {
    bar.append(button('stop experiment',() => edit('control',{id:item.id,action:'stop'})));
  }
  if (item.kind === 'control') {
    bar.append(button('open owner',() => openItem(item.owner)));
    if (item.outcome?.recording) bar.append(button('open saved window',() => openItem(item.outcome.recording)));
  }
  if (item.kind === 'recording') {
    bar.append(button('export', () => edit('export',{id:item.id})));
    if (active(item) && item.origin === 'local') {
      for (const action of ['stop','terminate','save']) {
        if (action === 'terminate' && item.preview?.mode === 'attach') continue;
        if (action === 'save' && !item.plan?.rolling) continue;
        bar.append(button(action === 'save' ? 'save window' : action, () =>
          edit('control',{id:item.id,action,...(action === 'save' ? {start_ns:0,end_ns:0} : {})})));
      }
    }
  }
}

function copy(value) {
  navigator.clipboard.writeText(json(value)).then(() => notify('citation copied'),e => notify(e.message,true));
}

function evidence(item) {
  show('evidence',item);
  const links = $('links');
  links.replaceChildren();
  const bar = element('div',null,'tools');
  if (item.experiment) bar.append(button('open experiment',() => openItem(item.experiment)));
  for (const id of Array.isArray(item.links) ? item.links : []) {
    if (typeof id === 'string') bar.append(button('open ' + short(id),() => openItem(id,item.versions?.[id])));
  }
  for (const file of Array.isArray(item.originals) ? item.originals : []) {
    bar.append(button('original · ' + file.format, () => edit('original',{id:item.id,artifact:file.id})));
  }
  for (const ref of (Array.isArray(item.refs) ? item.refs : []).slice(0,8)) {
    const row = ref?._row ?? ref?.row;
    const id = ref?._recording ?? ref?.recording ?? selection?.id;
    if (row && id) bar.append(button('observation ' + short(row), () =>
      query({id,revision:selection?.revision,query:{op:'rows',where:{_row:row}}})));
  }
  if (item._artifact) bar.append(button('original bytes', () => edit('original',{id:item._recording,artifact:item._artifact})));
  links.append(bar);
}

function table(rows,onSelect = evidence) {
  const root = $('results');
  root.replaceChildren();
  if (!rows.length) {
    root.append(element('p','no rows on this page'));
    return;
  }
  const keys = Array.from(new Set(rows.flatMap(r => Object.keys(r))));
  const priority = ['title','status','frame','self','inclusive','name','value','unit','kind','time_ns','_source','id'];
  const order = k => priority.includes(k) ? priority.indexOf(k) : priority.length;
  const columns = keys.sort((a,b) => order(a)-order(b)).slice(0,9);
  const wrap = element('div',null,'scroll');
  const grid = element('table');
  const heading = grid.createTHead().insertRow();
  for (const name of ['evidence',...columns]) heading.append(element('th',name));
  const body = grid.createTBody();
  for (const row of rows) {
    const tr = body.insertRow();
    tr.insertCell().append(button('inspect', () => onSelect(row)));
    for (const key of columns) {
      const value = !Object.hasOwn(row,key) ? 'absent' : key === 'frame' ? frameName(row[key]) :
        key === 'refs' && Array.isArray(row.refs) ? String(row.refs.length) :
        key === 'stack' && Array.isArray(row.stack) ? row.stack.map(frameName).join(' → ') :
        typeof row[key] === 'string' ? row[key] : json(row[key]);
      tr.insertCell().textContent = (value?.length > 130) ? value.slice(0,130) + '…' : value;
    }
  }
  wrap.append(grid);
  root.append(wrap);
  if (keys.length > columns.length) root.append(element('small','inspect a row for every field and exact value'));
}

function clear() {
  for (const id of ['live','summary','results','chart','actions','links','evidence','raw']) $(id).replaceChildren();
  hide('inspect',true);
  $('follow').checked = false;
  subject = selection = page = null;
  stack.length = 0;
}

async function openItem(id,revision) {
  const turn = ++browsing;
  const item = await api('get',{id,revision});
  if (turn !== browsing) return;
  clear();
  subject = item;
  $('title').textContent = nameOf(item) + ' · ' + (item.status ?? item.kind);
  actions(item);
  evidence(item);
  show('raw',item);
  if (latest && !frozenPage) navigation(latest);
  const summary = $('summary');
  summary.append(element('p','version ' + item.version),element('pre', json(item.summary ?? item.plan ?? item,true)));
  if (item.kind === 'recording') {
    hide('inspect',false);
    $('criteria').value = '{}';
    $('view').value = 'rows';
    $('measure').value = '';
    $('revision').textContent = 'select a view';
    $('save').disabled = true;
    $('previous').disabled = true;
    hide('more',true);
    hide('following',true);
    if (!item.plan?.rolling) await query({id,revision:revision ?? item.revision,query:{op:'rows'}});
    else {
      $('summary').prepend(element('p','save an interval before inspecting rolling history'));
      if (active(item)) await refresh();
    }
  }
  if (item.kind === 'selection' && item.query) {
    const source = item.input ?? item.links?.[0];
    if (source) {
      $('actions').append(button('reopen selection',() => query({id:source,revision:item.view,source:item.source ?? undefined,query:item.query})),
        button('apply to latest',() => query({id:source,source:item.source ?? undefined,query:item.query})));
    }
  }
}

function renderQuery(input,response) {
  const {rows = [],result = {}} = response;
  selection = {...input,revision:response.revision};
  page = response;
  show('raw',response);
  hide('inspect',false);
  hide('more',!response.cursor);
  $('previous').disabled = stack.length === 0;
  $('save').disabled = false;
  hide('following',!response.provisional);
  if (!response.provisional) $('follow').checked = false;
  $('revision').textContent = ($('follow').checked ? 'following · ' : 'frozen · ') + short(input.id) + ' / ' + short(response.revision);
  $('view').value = input.query.op ?? 'rows';
  $('measure').value = input.query.measure ?? '';
  $('criteria').value = json(input.query,true);
  const summary = $('summary');
  summary.replaceChildren();
  for (const key of ['reason','population','untimed','measure','unit','total','included','excluded','indeterminate','filtered_weight','unresolved','lost','truncated_weight','coverage','value']) {
    if (key in result) summary.append(element('strong',key + ' ' + json(result[key])));
  }
  if (response.cursor || input.cursor || result.next_offset != null) {
    summary.append(element('p','partial page · the chart and table show only the rows here','warning'));
  }
  if (response.provisional) summary.append(element('p','provisional · sources may still publish data','warning'));
  if (response.summary) {
    const detail = element('details');
    detail.append(element('summary','source outcomes and checks'),element('pre',json(response.summary,true)));
    detail.open = ['failed','partial','uncertain'].includes(response.status);
    summary.append(detail);
  }
  if (result.untimed) summary.append(button('include untimed rows', () => query({...selection,cursor:undefined,query:{...input.query,op:'rows'}})));
  const chart = $('chart');
  chart.replaceChildren();
  if (input.query.op === 'timeline') {
    timeline(chart,rows,evidence,(interval,row) => {
      const where = {...input.query.where};
      for (const k of ['clock','epoch','_source','target']) if (row[k] != null) where[k] = row[k];
      query({...selection,cursor:undefined,query:{...input.query,where,interval}});
    });
  }
  if (input.query.op === 'paths') {
    flame(chart,rows,result.total,evidence,(op,row) => query({...selection,cursor:undefined,query:{...input.query,op,frame:row.frame}}));
  }
  table(rows);
}

async function query(input,back = false) {
  $('follow').checked = false;
  const turn = ++browsing;
  const response = await api('query',input);
  if (turn !== browsing) return;
  if (selection && !back) stack.push(selection);
  if (back) stack.pop();
  renderQuery(input,response);
}

function selectedQuery() {
  const query = parse($('criteria').value);
  query.op = $('view').value;
  const measure = $('measure').value.trim();
  if (measure) query.measure = measure;
  else delete query.measure;
  return {...selection,id:selection?.id ?? subject.id,query,cursor:undefined};
}

function editorFields(name, input) {
  const fields = $('fields');
  fields.replaceChildren();
  const keys = {
    investigate:['title','notes'],save:['title'],import:['path','format','title'],inspect:['path','format'],
    status:['search'],request:['request'],sdk:['language'],get:['id'],export:['id','path']
  }[name] ?? [];
  function update(key,value) {
    const data = parse($('arguments').value);
    data[key] = value;
    $('arguments').value = json(data,true);
  }
  for (const key of keys) {
    const label = element('label',key);
    const box = element('input');
    box.value = input[key] ?? '';
    box.oninput = () => update(key,box.value);
    label.append(box);
    fields.append(label);
  }
  if (name === 'investigate' && latest) {
    const choices = element('fieldset');
    choices.append(element('legend','link project evidence'));
    const ids = new Set(input.links ?? []);
    for (const item of [...latest.recordings,...latest.selections,...latest.experiments]) {
      const label = element('label');
      const box = element('input');
      box.type = 'checkbox';
      box.checked = ids.has(item.id);
      box.onchange = () => {
        if (box.checked) ids.add(item.id); else ids.delete(item.id);
        update('links',[...ids]);
      };
      label.append(box, ' ' + nameOf(item) + ' · ' + short(item.id));
      choices.append(label);
    }
    fields.append(choices);
  }
  $('key').textContent = input.request ? 'request ' + input.request : '';
}

function edit(name,initial = {}) {
  const op = catalog.find(o => o.name === name);
  const input = {...initial};
  if (name === 'preview' && !input.plan) input.plan = {mode:'launch',argv:[]};
  for (const key of op.inputSchema.required) {
    if (input[key] != null) continue;
    const type = op.inputSchema.properties[key].type;
    input[key] = key === 'request' && op.effect !== 'read' ? crypto.randomUUID() :
      type === 'array' ? [] : type === 'object' ? {} : type === 'integer' ? 0 : '';
  }
  $('operation').value = name;
  $('explanation').textContent = op.description;
  $('destination').textContent = op.effect + ' · ' + projectPath + ' · ' + (project ?? 'new project');
  $('submit').textContent = op.effect === 'read' ? name : 'confirm ' + name;
  if (name === 'import') $('explanation').textContent += '. the full original is retained, including observations outside any filter';
  $('arguments').value = json(input,true);
  editorFields(name,input);
  $('structured').open = !$('fields').childElementCount || name === 'save';
  if (name === 'control') {
    const effects = {stop:'stop observing or end this experiment. the workload can continue.',
      terminate:'terminate the owned workload and end observation.',
      save:'save this interval as a recording. collection continues.'};
    $('explanation').textContent = effects[input.action] ?? op.description;
  }
  $('issue').textContent = '';
  hide('new-key',!input.request);
  show('schema', op.inputSchema);
  if (!$('editor').open) $('editor').showModal();
}

async function execute(name,input) {
  const turn = ++browsing;
  const response = await api(name,input);
  if (turn !== browsing) return;
  clear();
  if (name === 'init') {
    notify('project created');
    return refresh();
  }
  if (name === 'query') {
    input.query ??= {};
    renderQuery(input,response);
    return;
  }
  page = response;
  $('title').textContent = name + ' · ' + (response.status ?? response.id ?? 'result');
  show('raw',response);
  evidence(response);
  const actions = $('actions');
  if (name === 'preview') actions.append(button('review launch', () => edit('record',{plan:input.plan,preview:response})));
  if (name === 'schedule') actions.append(button('review experiment', () => edit('experiment',{method:input.method,preview:response})));
  if (name === 'remove_preview') actions.append(button('review removal', () => edit('remove',{id:input.id,preview:response})));
  if (name === 'inspect') {
    $('summary').append(element('p','temporary view · importing copies the whole file, including data outside this selection'));
    actions.append(button('review import', () => edit('import',{path:input.path,format:input.format,sha256:response.sha256})));
  }
  if (response.id && name !== 'remove') actions.append(button('open ' + short(response.id),() => openItem(response.id)));
  const rows = response.rows ?? response.result?.rows;
  if (name === 'inspect') {
    $('summary').append(element('p', 'file ' + input.path + ' · ' + response.size + ' bytes · sha256 ' + response.sha256));
    actions.append(button('change file query',() => edit('inspect',input)));
    if (input.query?.op === 'timeline') timeline($('chart'),rows,evidence,interval =>
      edit('inspect',{...input,query:{...input.query,interval}}));
  }
  if (Array.isArray(rows)) {
    table(rows);
    if (input.query?.op === 'paths') flame($('chart'),rows,response.result?.total,evidence,(op,row) =>
      edit('inspect',{...input,query:{...input.query,op,frame:row.frame}}));
  } else $('results').append(element('pre',json(response,true)));
  if (catalog.find(op => op.name === name).effect !== 'read') await refresh();
}

$('find').onsubmit = event => {event.preventDefault(); search = $('search').value.trim(); refresh();};
$('open').onclick = () => {
  const ref = $('search').value.trim();
  if (ref.startsWith('{')) {
    const citation = parse(ref);
    if (citation.project !== project) throw Error('this citation belongs to a different project');
    return openItem(citation.id,citation.revision);
  }
  return openItem(ref);
};
$('refresh').onclick = () => refresh();
function freeze() {
  $('follow').checked = false;
  if (selection) $('revision').textContent = 'frozen · ' + short(selection.id) + ' / ' + short(selection.revision);
}
$('follow').onchange = () => {
  if (!$('follow').checked) return freeze();
  $('monitor').checked = true;
  $('revision').textContent = 'following · ' + short(selection.id) + ' / ' + short(selection.revision);
  refresh();
};
$('view').onchange = $('measure').oninput = () => {
  freeze();
  $('save').disabled = true;
};
$('criteria').oninput = () => {
  freeze();
  $('save').disabled = true;
  try {
    const query = parse($('criteria').value);
    if (query.op) $('view').value = query.op;
    $('measure').value = query.measure ?? '';
  } catch { /* validate the complete expression when applied */ }
};
$('chart').addEventListener('focusin',freeze);
$('results').addEventListener('focusin',freeze);
$('monitor').onchange = () => {
  if ($('monitor').checked) refresh();
  else {
    freeze();
    $('live').prepend(element('p','monitor paused · displayed readings are stale','warning'));
  }
};
$('apply').onclick = () => query(selectedQuery());
$('update').onclick = () => query({...selectedQuery(),revision:undefined});
$('save').onclick = () => {
  freeze();
  const {id,source,revision,query} = selection;
  edit('save',{id,source,revision,query});
};
$('more').onclick = () => query({...selection,cursor:page.cursor});
$('previous').onclick = () => query(stack.at(-1),true);
$('operations').onclick = () => edit('status');
for (const b of document.querySelectorAll('[data-op]')) b.onclick = () => edit(b.dataset.op);
$('operation').onchange = () => edit($('operation').value);
$('arguments').oninput = () => {
  try {
    editorFields($('operation').value,parse($('arguments').value));
  } catch {
    $('fields').replaceChildren();
    $('key').textContent = '';
  }
};
$('new-key').onclick = () => {
  const args = parse($('arguments').value);
  $('arguments').value = json({...args,request:crypto.randomUUID()},true);
  $('arguments').oninput();
};
$('close').onclick = () => $('editor').close();
$('command').onsubmit = async event => {
  event.preventDefault();
  const name = $('operation').value;
  try {
    const input = parse($('arguments').value);
    if (!input || typeof input !== 'object' || Array.isArray(input)) throw Error('expected a JSON object');
    if (typeof input?.title === 'string' && !input.title.trim()) throw Error('enter a title');
    if (name === 'remove') {
      const impact = await api('remove_preview',{id:input.id});
      if (json(impact) !== json(input.preview)) {
        edit('remove',{...input,preview:impact,request:crypto.randomUUID()});
        throw Error('review the current removal impact and submit again');
      }
    }
    if (name === 'remove' && !confirm('remove the reviewed material and invalidate the listed dependencies?')) return;
    $('submit').disabled = true;
    $('operation').disabled = true;
    if (input.request) notify('request ' + input.request + ' · use request to recover a lost reply');
    await execute(name,input);
    $('editor').close();
  } catch (error) {
    $('issue').textContent = error.message;
    notify(error.message,true);
  } finally {
    $('submit').disabled = false;
    $('operation').disabled = false;
  }
};
window.addEventListener('error',e => notify(e.message,true));
window.addEventListener('unhandledrejection',e => notify(e.reason.message,true));

const info = await api('catalog');
catalog = info.operations;
projectPath = info.project;
for (const op of catalog) $('operation').append(new Option(op.name + ' · ' + op.effect,op.name));
await refresh();
setInterval(() => { if ($('monitor').checked && !frozenPage && project) refresh(); },2500);
