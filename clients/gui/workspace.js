import { button, element, flame, frameName, json, parse, timeline } from './charts.js';
import {editorFields} from './forms.js';
import {discovery} from './discovery.js';

const $ = id => document.getElementById(id);
const token = location.hash.slice(1) || sessionStorage.getItem('hunin');
if (location.hash) {
  history.replaceState(null, '', '/');
  sessionStorage.setItem('hunin', token);
}
let project, projectPath, catalog, subject, selection, page, latest, scope, restricted;
let browsing = 0;
let reading = false;
let historical = false;
let activePage = false;
let activeRead = 0;
const stack = [];
const active = item => ['active', 'accepted', 'running', 'pending', 'paused'].includes(item?.status);
const allowed = name => catalog.some(op => op.name === name);
const short = value => String(value ?? '').slice(0, 10);
const nameOf = item => {
  if (item.title) return item.title;
  if (item.kind === 'control') return item.action + ' · ' + short(item.owner);
  if (item.plan?.pid) return 'attached pid ' + item.plan.pid;
  if (item.case) return item.case + ' · trial ' + item.trial + (item.warmup ? ' · warmup' : '');
  if (item.interval) return 'saved window · ' + item.interval.join('–') + ' ns';
  return item.plan?.argv?.[0] ?? item.kind ?? item.id;
};
const show = (id, value) => { $(id).textContent = json(value, true); };
const hide = (id, value) => { $(id).hidden = value; };

function notify(text = '', error = false) {
  if (!$('notice')) return;
  $('notice').textContent = text;
  $('notice').classList.toggle('error', error);
  hide('notice', !text);
}

async function api(operation, input = {},signal) {
  const response = await fetch('/api', {
    method:'POST', signal,
    headers:{'Content-Type':'application/json',Authorization:'Bearer ' + token},
    body:json({operation,input:{...input,project},scope})
  });
  if (response.status === 409 || response.status === 403) {
    document.body.replaceChildren(element('p',response.status === 403 ? 'reopen the private link printed by hunin gui' :
      'access changed or unavailable. reload to reopen the permitted workspace.'));
    if (response.status === 409 && scope) location.reload();
    throw Error('access unavailable');
  }
  const result = parse(await response.text());
  if (!response.ok) throw Error(result.error);
  return result;
}

function link(name, onClick, description) {
  const item = button(name, onClick);
  if (description) item.append(element('small',description));
  return item;
}

async function activeWork(current,cursor) {
  const turn = ++activeRead;
  if (cursor) activePage = true;
  let status;
  try {
    status = current ?? await api('status',{active_only:true,cursor});
  } catch (error) {
    if (turn === activeRead) activePage = false;
    throw error;
  }
  if (turn !== activeRead) return;
  activePage = !!cursor;
  const activeItems = [...status.recordings,...status.experiments].filter(active);
  const running = $('running');
  const focus = running.contains(document.activeElement) ? document.activeElement : null;
  const oldId = focus?.closest('[data-id]')?.dataset.id;
  running.replaceChildren();
  if (activeItems.length) running.append(element('h3','active at ' + short(status.revision)));
  for (const item of activeItems) {
    const line = element('div',null,'tools');
    line.dataset.id = item.id;
    const open = button((activePage ? 'open latest · ' : '') + nameOf(item) + ' · ' + short(item.id),() => openItem(item.id));
    line.append(open,element('small',item.status));
    if (!activePage) line.append(activeControls(item));
    running.append(line);
    if (oldId === item.id) [...line.querySelectorAll('button')].find(b => b.textContent === focus.textContent)?.focus({preventScroll:true});
  }
  if (status.active_only && status.cursor) running.append(button('more active work',() => activeWork(null,status.cursor)));
  if (activePage) running.append(button('current active work',() => activeWork()));
}

function navigation(status) {
  const nav = $('history');
  const focused = nav.contains(document.activeElement) && document.activeElement.dataset.id;
  nav.replaceChildren();
  let empty = true;
  if (search) nav.append(element('small',status.scope + ' · ' + status.total + ' matches at ' +
    short(status.revision) + ' · ' + status.search_coverage));
  for (const group of ['recordings','investigations','knowledge','selections','comparisons','methods','experiments','controls','exports','inspections']) {
    const items = status[group] ?? [];
    if (!items.length) continue;
    empty = false;
    nav.append(element('h3',group));
    for (const item of items) {
      const entry = link(nameOf(item), () => openItem(item.id,item.match ? status.revision : frozenPage),
        [item.category,item.state,item.status,item.review?.issues.length ? 'needs review' : '',short(item.id)].filter(Boolean).join(' · '));
      entry.dataset.id = item.id;
      entry.setAttribute('aria-current',String(item.id === subject?.id));
      nav.append(entry);
      if (item.match) {
        const {pointer,source,row,_generation} = item.match;
        const label = [source,short(_generation),pointer].filter(Boolean).join(' · ');
        entry.append(element('small',label));
        if (row && allowed('query')) nav.append(button('matching observation ' + short(row), () =>
          execute('query',{id:item.id,revision:status.revision,source,query:{where:{_row:row}}})));
        if (allowed('read')) nav.append(button('read match ' + short(item.id), () =>
          execute('read',{id:item.id,revision:status.revision,row,pointer})));
      }
      if (item.id === focused) entry.focus({preventScroll:true});
    }
  }
  if (empty) nav.append(element('p', 'no matching work at this revision'));
  if (status.cursor) nav.append(button('more results', () => refresh({cursor:status.cursor,revision:status.revision})));
  if (frozenPage) nav.append(button('first page', () => refresh()));
}

let search = '';
let frozenPage;
async function refresh({cursor,revision,keepHistory} = {}) {
  if (reading || !allowed('status')) return;
  reading = true;
  const requested = search;
  try {
    if (keepHistory && frozenPage) {
      const current = await api('status',{active_only:true});
      if (!activePage) await activeWork(current);
      await monitor(current.revision);
      return;
    }
    const status = await api('status', {search:requested || undefined,cursor,revision});
    if (requested !== search) return;
    project = status.project;
    if (!revision) latest = status;
    frozenPage = revision;
    $('project').textContent = projectPath + ' · ' + short(project);
    $('latest').textContent = (revision ? 'history ' : 'latest ') + short(status.revision);
    navigation(status);
    if (!activePage) await activeWork(!requested && !revision && !status.cursor ? status : null);
    if (requested !== search) return;
    if (!subject && !selection && !page) {
      $('title').textContent = 'project overview';
      $('actions').replaceChildren(button('discover capabilities', () => execute('discover',{})),
        button('inspect a file', () => edit('inspect')),button('sdk guidance', () => edit('sdk')));
      if (restricted) $('actions').replaceChildren();
      show('evidence',status.space ?? status);
      table(Object.entries(status).flatMap(([group,items]) => Array.isArray(items) ? items.map(item =>
        ({group,id:item.id,title:nameOf(item),status:item.status,version:item.version})) : []), r => openItem(r.id,requested || revision ? status.revision : undefined));
      show('raw',status);
    }
    if (!revision) await monitor(status.revision);
  } catch (error) {
    if ($('monitor')?.checked && rolling) renderRolling('monitor update failed');
    notify(error.message,true);
    if (!project && allowed('init')) $('actions').replaceChildren(button('create project',() => edit('init')));
  } finally {
    reading = false;
    if (requested !== search) refresh();
  }
}

async function monitor(revision) {
  if ($('follow').checked && selection && selection.revision !== revision) {
    const previous = selection;
    const turn = browsing;
    const input = {...previous,revision,cursor:undefined};
    const update = await api('query',input);
    if (turn === browsing && $('follow').checked && $('monitor').checked) {
      const old = page.result?.included;
      stack.push(previous);
      if (stack.length > 64) stack.shift();
      renderQuery(input,update);
      $('summary').prepend(element('p','updated from ' + short(previous.revision) + ' · previously included ' + old));
      $('summary').append(button('review new publications',() => execute('changes',
        {from:previous.revision,revision:update.revision,id:previous.id})));
    }
  }
  if (subject && !historical && active(subject) && $('monitor').checked) {
    const id = subject.id;
    const item = await api('get',{id});
    if (historical || subject?.id !== id || !$('monitor').checked) return;
    const changed = item.version !== subject.version;
    subject = item;
    if (changed) {
      actions(item);
      $('title').textContent = nameOf(item) + ' · ' + item.status;
      if (!selection) evidence(item);
    }
    if (active(item) && item.plan?.rolling && allowed('monitor')) {
      const metrics = await api('monitor',{id});
      if (!historical && subject?.id === id && $('monitor').checked) {
        rolling = {id,metrics,received:new Date().toLocaleTimeString()};
        renderRolling();
      }
    } else {
      rolling = null;
      $('live').textContent = 'latest status · ' + item.status + ' · evidence below stays at the selected revision';
    }
  }
}

function counterScope(row) {
  return [row.pmu == null ? 'no explicit PMU' : 'PMU ' + row.pmu,
    row.cpu_filter == null ? 'no CPU filter' : 'CPU ' + row.cpu_filter,
    'privilege ' + row.privilege_filter, row.group == null || row.group === 'independent' ?
      'independent' : 'group ' + row.group].join(' · ');
}

let rolling;
function renderRolling(stale) {
  const live = $('live');
  const {id,metrics,received} = rolling;
  if (!live || historical || subject?.id !== id) return;
  const range = window => window.first_ns == null ? 'empty' : window.first_ns + ' to ' + window.last_ns + ' ns';
  live.replaceChildren();
  if (stale) live.append(element('p',stale + ' · displayed readings are stale','warning'));
  live.append(element('p','received ' + received + ' · rolling history ' + range(metrics) +
    ' · ' + metrics.available_rows + ' of ' + metrics.max_rows + ' rows · ' +
    metrics.bytes + ' of ' + metrics.max_bytes + ' bytes · ' + metrics.evictions + ' evicted'));
  for (const [source,window] of Object.entries(metrics.sources || {})) {
    live.append(element('small',source + ' · ' + window.state + ' · ' + range(window) + ' · ' +
      window.available_rows + ' rows · ' + (window.missed_intervals_in_latest_generation ?? 'unknown') + ' missed intervals'));
  }
  if (metrics.omitted_metric_updates) live.append(element('p',metrics.omitted_metric_updates + ' omitted metric updates'));
  for (const row of Object.values(metrics.metrics)) {
    const worker = row.worker == null ? '' : ' · ' + row.worker + (row.identity ? ' (' + row.identity + ')' : '');
    const device = row.device == null ? '' : ' · ' + row.device;
    const event = row.kernel_event_id == null ? '' : ' · kernel event ' + row.kernel_event_id;
    const uncertainty = row.alignment_uncertainty_ns ?? row.uncertainty_ns;
    const time = row.time_bounds ? 'observed from ' + row.time_bounds.join(' to ') :
      'observed at ' + row.time_ns + (uncertainty ? ' ± ' + uncertainty : '');
    const age = row.receipt_age_ns == null ? 'unknown' : row.receipt_age_ns + ' ns';
    live.append(element('strong',row.source + ' · ' + row.name + worker + device + event + ' · ' + row.value + ' ' + row.unit));
    if (event) {
      live.append(element('small',[counterScope(row),
        row.running_ns != null && 'running ' + row.running_ns + ' ns',
        row.enabled_ns != null && 'enabled ' + row.enabled_ns + ' ns',
        row.multiplexed && 'multiplexed',row.reset && 'reset',row.scaled && 'scaled'].filter(Boolean).join(' · ')));
    }
    live.append(element('small',[row.scope,row.target,row.continuity,time + ' ns',stale ? 'stale' : row.freshness,
        'receipt age at update ' + age].filter(Boolean).join(' · ')));
  }
  const raw = element('details');
  raw.append(element('summary','exact metrics at last update'),element('pre',json(metrics,true)));
  live.append(raw);
}

function activeControls(item) {
  const actions = element('div',null,'tools');
  if (item.kind === 'experiment' && item.status === 'paused' && item.admission === 'pause' && allowed('resume')) {
    actions.append(button('resume experiment',() => edit('resume',{id:item.id,expected_version:item.version})));
  }
  if (!allowed('control')) return actions;
  if (item.kind === 'recording' && item.origin === 'trial') {
    if (item.preview?.mode !== 'attach') actions.append(button('cancel trial', () =>
      edit('control',{action:'cancel',id:item.experiment,trial:item.id})));
    return actions;
  }
  if (item.origin !== 'local') return actions;
  if (item.kind === 'experiment') {
    if (allowed('signal') && ['waiting','working'].includes(item.external?.state)) {
      const ext=item.external, begin=ext.state==='waiting';
      actions.append(element('p',[ext.state,ext.case,ext.phase,ext.definition.boundary].filter(Boolean).join(' · ')),
        button(begin?'begin operation':'report completion',()=>edit('signal',{
          id:item.id,trial:ext.recording,boundary:begin?'begin':'finish',...(begin?{}:{report:{completed_work:null,outcome:null}})
        })));
    }
    if (!item.admission) {
      actions.append(button('pause after trial',() => edit('control',{id:item.id,action:'pause'})));
    }
    if (item.admission !== 'stop_admission') {
      actions.append(button('end after trial',() => edit('control',{id:item.id,action:'stop_admission'})));
    }
  } else if (item.status === 'active') {
    for (const action of ['add_source','remove_source']) {
      actions.append(button(action.replace('_',' '),() => edit('control',{id:item.id,action})));
    }
  }
  for (const action of ['stop','terminate','save']) {
    if (action === 'terminate' && (item.kind !== 'recording' || item.preview?.mode === 'attach')) continue;
    if (action === 'save' && !item.plan?.rolling) continue;
    const text = action === 'save' ? 'save window' : action === 'stop' ?
      (item.kind === 'experiment' ? 'stop experiment' : 'stop observing') : 'terminate workload';
    actions.append(button(text,() => {
      const input = {id:item.id,action};
      if (action === 'save' && rolling?.id === item.id && rolling.metrics.last_ns != null) {
        input.start_ns = rolling.metrics.first_ns;
        input.end_ns = BigInt(rolling.metrics.last_ns) + 1n;
      }
      edit('control',input);
    }));
  }
  return actions;
}

function actions(item) {
  const bar = $('actions');
  const view = {id:item.id,revision:historical ? item.revision : undefined};
  bar.replaceChildren(button('copy citation', () => copy({id:item.id,revision:item.revision ?? item.version,project})),
    button('related work', () => execute('related',view)),
    button('changes since this version', () => execute('changes',{from:item.version})));
  if (item.kind === 'recording') bar.append(button('recording changes',() =>
    execute('changes',{id:item.id,from:item.version})));
  if (historical) bar.append(button('open latest status',() => openItem(item.id)));
  if (['selection','comparison','knowledge','investigation'].includes(item.kind)) {
    bar.append(button(historical ? 'check historical relevance' : 'check relevance',() => edit('relevance',view)));
  }
  if (item.kind === 'method') {
    if (allowed('schedule')) bar.append(button('preview method', () => edit('schedule',{
      method_id:item.id,method_version:item.version,...(item.definition.requires_binding ? {method:item.definition.method} : {})
    })));
    if (allowed('save_method')) bar.append(button('revise method', () => edit('save_method',{
      id:item.id,expected_version:item.version,title:item.title,method:item.definition.method
    })));
    bar.append(button('copy definition', () => copy(item.definition)));
  }
  if (['selection','experiment'].includes(item.kind)) {
    bar.append(button('compare',() => edit('compare_saved',{a:[{[item.kind]:item.id}]})));
  }
  if (restricted) return;
  const citation = {links:[item.id],versions:{[item.id]:item.version}};
  bar.append(button('history', () => execute('history',{id:item.id})));
  if (allowed('knowledge')) bar.append(button('add linked knowledge', () => edit('knowledge',citation)));
  if (allowed('remove')) bar.append(button('review removal', () => execute('remove_preview',{id:item.id})));
  if (allowed('investigate') && item.kind === 'investigation') {
    const {id,title,links,notes,entries,version} = item;
    bar.append(button('edit investigation', () => edit('investigate',{id,title,links,notes,entries,expected_version:version})));
  } else if (allowed('investigate')) {
    bar.append(button('link to a question', () => edit('investigate',citation)));
  }
  if (allowed('knowledge') && item.kind === 'knowledge') {
    const {id,title,category,notes,state,links,versions,details,dependencies,resolution,version} = item;
    bar.append(button('revise', () => edit('knowledge',
      {id,title,category,notes,state,links,versions,details,dependencies,resolution,expected_version:version})),
      button('dispute', () => edit('knowledge',{category:'disagreement',...citation})));
  }
  if (active(item) && !historical) {
    bar.prepend(activeControls(item));
    bar.append(button('wait',() => edit('wait',{id:item.id,timeout_ms:30000})));
  }
  if (item.kind === 'control') {
    bar.append(button('open owner',() => openItem(item.owner)));
    if (item.outcome?.recording) bar.append(button('open saved window',() => openItem(item.outcome.recording)));
  }
  if (item.kind === 'recording') {
    if (allowed('export') && !active(item)) {
      bar.append(button('export recording', () => edit('export',{id:item.id,revision:item.revision})));
    }
    if (item.plan) bar.append(button('recording plan', () => evidence(item.preview ?? item.plan)));
  }
}

async function copy(value,label = 'citation') {
  await api('check_access');
  await navigator.clipboard.writeText(typeof value === 'string' ? value : json(value));
  notify(label + ' copied');
}

function countInputs(bar,spec,item,population,navigate) {
  const querySpec = {...spec,op:'references',population};
  // Count sorting and offsets apply to the summary, not the observations.
  delete querySpec.sort;
  delete querySpec.offset;
  let label = 'all input references';
  if (item.group && querySpec.group_by && population === 'rows') {
    const keys = [querySpec.group_by].flat();
    if (keys.every(k => !['and','or'].includes(k))) {
      const criteria = keys.map(k => ({[k]:Object.hasOwn(item.group,k) ?
        {eq:item.group[k]} : {present:false}}));
      if (querySpec.where) criteria.unshift(querySpec.where);
      querySpec.where = {and:criteria};
      label = 'references for this group';
    }
  }
  if (item.omitted_count) bar.append(element('small',item.omitted_count + ' references omitted from summary'));
  bar.append(button(label,() => navigate(querySpec)));
}

// Only derived rows carry navigation references. The same keys can be arbitrary
// payload in a producer's own observations.
function analysisInputs(bar,item,spec,result,navigate,reference) {
  if (result?.op === 'count' || (result?.op === 'rows' && spec.group_by)) {
    countInputs(bar,spec,item,result.population,navigate);
  }
  const refs = Array.isArray(item.refs) ? item.refs : [item.input,item.origin];
  const inputs = element('div',null,'tools');
  function reveal(first) {
    inputs.replaceChildren();
    if (first) inputs.append(button('previous references',() => reveal(first-8)));
    for (const ref of refs.slice(first,first+8)) {
      const link = ref && reference(ref);
      if (link) inputs.append(link);
    }
    if (first+8 < refs.length) inputs.append(button('next references',() => reveal(first+8)));
  }
  reveal(0);
  if (inputs.childElementCount) bar.append(inputs);
}

function evidence(item,kind) {
  show('evidence',item);
  const links = $('links');
  links.replaceChildren();
  const bar = element('div',null,'tools');
  // Observations and inspected files can contain arbitrary fields named
  // originals, recording, links or refs. Only the project owns file actions.
  const projectItem = item === subject || kind === 'project';
  const viewed = selection && page.rows?.includes(item) ? selection : null;
  const derived = viewed && !item._row;
  if (projectItem || kind === 'trial' || (derived && viewed.query.op === 'fields')) {
    const recording = item.actual?.recording ?? item.recording;
    if (typeof recording === 'string') bar.append(button('open recording',() => openItem(recording)));
    if (typeof item.experiment === 'string') bar.append(button('open experiment',() => openItem(item.experiment)));
  }
  if (derived && viewed.query.op === 'fields' && typeof item.path === 'string') {
    const inspect = (op,condition) => {
      const spec = {...viewed.query,op};
      const clauses = [];
      if (item.generation != null) clauses.push({_generation:item.generation});
      if (spec.where) clauses.push(spec.where);
      if (condition === undefined) spec.group_by = item.path;
      else clauses.push({[item.path]:condition});
      if (clauses.length) spec.where = {and:clauses};
      query({...viewed,id:item.recording ?? viewed.id,also:undefined,
        source:item.source ?? undefined,cursor:undefined,query:spec});
    };
    bar.append(button('group by ' + item.path,() => inspect('count')),
      button('present',() => inspect('rows',{present:true})),
      button('missing',() => inspect('rows',{present:false})),
      button('explicit null',() => inspect('rows',null)));
  }
  for (const id of projectItem && Array.isArray(item.links) ? item.links : []) {
    if (typeof id === 'string') bar.append(button('open ' + short(id),() => openItem(id,item.versions?.[id] ?? item.view)));
  }
  const files = projectItem && item.kind === 'recording' && allowed('original') && item.originals;
  for (const file of Array.isArray(files) ? files : []) {
    if (typeof file?.id !== 'string' || !file.id) continue;
    const citation = {id:item.id,artifact:file.id,revision:item.revision};
    bar.append(element('small',file.format + ' · ' + file.size + ' bytes · sha256 ' + file.sha256));
    if (file.removed_at) bar.append(element('small','original removed · ' + file.removed_at,'warning'));
    else bar.append(button('inspect original', () => execute('original',citation)));
    if (file.interpretation) bar.append(element('small', [file.interpretation,file.reason,...(file.tables ?? [])].filter(Boolean).join(' · ')));
    if (file.historical) bar.append(element('small','imported interpretation · ' + (file.historical.interpretation ?? 'unknown')));
    if ((file.delivery?.rows != null || file.projected_rows != null) && allowed('query')) bar.append(button('inspect decoded rows', () =>
      query({...citation,source:file.source,query:{op:'rows'}})));
    if (!file.removed_at && allowed('export')) bar.append(button('export original',() => edit('export',citation)));
    if (!file.removed_at && allowed('remove') && !active(item)) bar.append(button('review original removal',
      () => execute('remove_preview',{id:item.id,artifact:file.id})));
  }
  if (derived) analysisInputs(bar,item,viewed.query,page.result,
    spec => query({...viewed,cursor:undefined,query:spec}), ref => {
      const row = ref._row, id = ref._recording;
      if (typeof row === 'string' && typeof id === 'string') return button('observation ' + short(row), () =>
        query({id,revision:viewed.revision,query:{op:'rows',where:{_row:row}}}));
    });
  if (viewed && typeof item._recording === 'string' && typeof item._row === 'string') {
    const coordinates = {id:item._recording,revision:viewed.revision};
    if (viewed.query.op === 'references') bar.append(button('open observation',() =>
      query({...coordinates,query:{op:'rows',where:{_row:item._row}}})));
    if (allowed('read')) bar.append(button('read field bytes',() =>
      edit('read',{...coordinates,row:item._row,pointer:''})));
  }
  if (derived && viewed.query.op === 'relations' && item.link?.from != null && item.link?.to != null) {
    for (const side of ['from','to']) {
      const follow = relation_scope => query({...viewed,cursor:undefined,
        query:{op:'relations',node:item.link[side],relation_scope}});
      bar.append(button('follow ' + side + ' in scope',() => follow(item.scope)),
        button('find ' + side + ' across scopes',() => follow(undefined)));
    }
  }
  if (viewed && item._row && (item.end_ns != null || item.end != null)) {
    bar.append(button('check temporal overlap',() => query({...viewed,cursor:undefined,
      query:{op:'overlap',anchor:item._row}})));
  }
  const artifact = viewed && item._recording && item._artifact;
  if (artifact && allowed('query') && item.kind === 'instruments.event' && typeof item.stack_ref === 'string' && !item.stack) {
    bar.append(button('stack definition', () => query({
      id:item._recording,artifact:item._artifact,revision:viewed.revision,
      query:{op:'rows',where:{stack_ref:item.stack_ref,stack:{present:true}}}
    })));
  }
  if (artifact && allowed('original')) bar.append(button('original bytes', () => edit('original',
    {id:item._recording,artifact:item._artifact,revision:viewed.revision})));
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
  const priority = ['title','status','required','available','coverage','scope','frame','self','inclusive','name','value','unit','kind','time_ns','_source','id','path','source','recording','generation'];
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
  hide('copy-query',true);
  $('measures').replaceChildren();
  $('source').replaceChildren(new Option('all sources',''));
  $('follow').checked = false;
  subject = selection = page = rolling = null;
  historical = false;
  stack.length = 0;
}

function browserChoices(item) {
  const summary = $('summary');
  const result = item.result;
  if (!result) {
    summary.append(element('p',item.reason ?? 'inspection outcome uncertain. this request will not attach again.','warning'));
    return;
  }
  summary.append(element('h3','Chromium · PID ' + result.pid + ' · ' + (result.version.product ?? 'version unknown')),
    element('p',result.scope),
    element('p','omitted frames ' + result.omitted_frames + (result.workers_requested ?
      ' · omitted workers ' + result.omitted_workers + ' · detached workers ' + result.workers_detached :
      ' · workers not inspected')));
  for (const {kind,selection,parent_frame} of result.contexts) {
    const row = element('article');
    row.append(element('h3',kind + ' · ' + (selection.worker ?? selection.frame ?? selection.target)));
    if (parent_frame) row.append(element('p','parent frame · ' + parent_frame));
    row.append(element('pre',json(selection,true)));
    if (allowed('preview')) row.append(button('prepare ' + kind + ' preview',() => edit('preview',{plan:{
      mode:'attach',pid:result.pid,lifetime:result.lifetime,duration_ms:1000,sources:['chromium.page'],browser_context:selection
    }})));
    $('results').append(row);
  }
}

async function openItem(id,revision) {
  const turn = ++browsing;
  const item = await api('get',{id,revision});
  if (turn !== browsing) return;
  clear();
  subject = item;
  historical = revision != null;
  $('title').textContent = nameOf(item) + ' · ' + (item.status ?? item.category ?? item.kind) +
    (historical ? ' · historical' : '');
  actions(item);
  evidence(item);
  show('raw',item);
  if (latest && !frozenPage) navigation(latest);
  const summary = $('summary');
  summary.append(element('p',(historical ? 'historical version ' : 'version ') + item.version));
  if (item.review) {
    summary.append(element('small',item.review.scope + ' at ' + item.revision));
    for (const issue of item.review.issues) {
      const target = issue.item?.id ?? issue.id;
      const label = [issue.issue,issue.item?.title,issue.item?.status,short(target)].filter(Boolean).join(' · ');
      summary.append(button(label,() => evidence(issue),'warning'));
      if (target && issue.issue !== 'unavailable') {
        summary.append(button('review ' + short(target),() => openItem(target,item.revision)));
      }
    }
  }
  if (item.kind === 'inspection') browserChoices(item);
  else if (item.kind === 'investigation' || item.kind === 'knowledge') {
    if (item.state) summary.append(element('strong',item.state));
    if (item.author) summary.append(element('p','supplied by ' + item.author + ' · unverified label'));
    if (item.reason) summary.append(element('p','reason · ' + item.reason));
    if (item.notes) summary.append(element('pre',item.notes));
    if (item.details) summary.append(element('pre',json(item.details,true)));
    if (item.resolution) summary.append(element('p','alternatives reviewed · ' + item.resolution.join(', ')));
    if (item.entries) summary.append(element('pre',json(item.entries,true)));
    if (item.unavailable) summary.append(element('p','missing evidence · ' + item.unavailable.join(', '),'warning'));
    if (item.links.length) table(item.links.map(id => ({id,revision:item.versions[id]})),row => openItem(row.id,row.revision));
  } else if (item.kind === 'experiment') {
    summary.append(element('h3','trial order'),element('p','planned ' + item.preview.trials.length +
      ' · recorded attempts, including warmups ' + item.links.length));
    if (item.summary?.reason) summary.append(element('p',item.summary.reason,'warning'));
    table(item.history ?? item.preview.trials,row => evidence(row,'trial'));
  } else if (item.kind === 'comparison') {
    summary.append(element('p','saved view ' + item.view + ' · method ' + item.method_version),
      element('pre',json(item.result,true)));
  } else if (item.kind === 'selection') {
    summary.append(element('p','saved view ' + item.view + ' · method ' + item.method_version),
      element('pre',json(item.query,true)));
  } else {
    summary.append(element('pre', json(item.summary ?? item.plan ?? item,true)));
  }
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
    else if (historical) summary.append(element('p','historical recording · open latest status to monitor current work'));
    else {
      $('summary').prepend(element('p','save an interval before inspecting rolling history'));
      if (active(item)) await refresh({keepHistory:true});
    }
  }
  if (item.kind === 'selection' && item.query) {
    const input = {id:item.input,also:(item.recordings ?? item.links).slice(1),source:item.source ?? undefined,artifact:item.artifact ?? undefined,query:item.query};
    $('actions').append(button('reopen selection',async () => {
      const turn = ++browsing;
      const saved = await api('get',{id:item.id,revision:item.version});
      if (turn === browsing) {
        renderQuery({...input,revision:saved.view},saved.result);
        $('summary').prepend(element('p','saved method version ' + saved.method_version + ' · ' + saved.title));
      }
    }));
    if (allowed('reevaluate')) $('actions').append(button('apply to latest',() =>
      execute('reevaluate',{id:item.id})),button('change calculation',() =>
      edit('reevaluate',{id:item.id,query:item.query})));
    if (item.previous) $('actions').append(button('previous assessment',() => openItem(item.previous,item.view)));
  }
}

function analysisSummary(summary,result) {
  for (const key of ['reason','population','untimed','measure','unit','total','included','excluded','indeterminate','filtered_weight','unresolved','lost','loss_reason','truncated_weight','exact','coverage','value']) {
    if (key in result) summary.append(element('strong',key + ' ' + json(result[key])));
  }
  if (result.partial_page) summary.append(element('p','partial page · the chart and table show only the rows here','warning'));
}

function renderQuery(input,response) {
  const {rows = [],result = {}} = response;
  selection = {...input,revision:response.revision};
  page = response;
  show('raw',response);
  hide('inspect',false);
  hide('copy-query',false);
  hide('more',!response.cursor);
  $('previous').disabled = stack.length === 0;
  $('save').disabled = false;
  hide('following',!response.provisional);
  if (!response.provisional) $('follow').checked = false;
  $('revision').textContent = ($('follow').checked ? 'following · ' : 'frozen · ') + short(input.id) + ' / ' + short(response.revision) + (input.artifact ? ' · original ' + short(input.artifact) : '');
  const sources = new Set([...(response.summary?.sources ?? []).map(s => s.id),
    ...rows.map(r => input.query.op === 'fields' ? r.source : r._source),input.source]);
  $('source').replaceChildren(new Option('all sources',''));
  for (const id of sources) if (typeof id === 'string') $('source').append(new Option(id,id));
  $('source').value = input.source ?? '';
  const measures = new Set();
  for (const row of rows) {
    const weights = row.weights ?? row.sample_types;
    if (Array.isArray(weights)) {
      for (const weight of weights) if (weight?.type && weight?.unit) measures.add(weight.type + '/' + weight.unit);
    }
  }
  if (measures.size) $('measures').replaceChildren(...[...measures].map(m => new Option(m,m)));
  $('view').value = input.query.op ?? 'rows';
  hide('delivery-help',$('view').value !== 'exact_count');
  $('measure').value = input.query.measure ?? '';
  $('criteria').value = json(input.query,true);
  const summary = $('summary');
  summary.replaceChildren();
  analysisSummary(summary,result);
  if (result.symbolization) {
    const info = result.symbolization;
    const count = info.method === 'PDB' ? info.resolved_offsets + ' distinct offsets resolved' :
      info.resolved + ' of ' + info.matched + ' matching frames resolved';
    summary.append(element('h3',info.method + ' · ' + info.build),
      element('p',count + ' before filters · ' + info.basis),
      button('open debug file',() => openItem(info.input.recording,response.revision)),
      button('symbol details',() => evidence(info)));
  }
  if (response.changes) {
    const {inputs,output,frame_mappings,method_changed,source_outcomes_changed,previous_view} = response.changes;
    summary.append(element('h3','changes since ' + short(previous_view)),
      element('p',inputs.added + ' inputs added · ' + inputs.removed + ' removed · ' +
        (method_changed ? 'calculation changed' : 'same calculation') + ' · frame mappings ' + frame_mappings),
      element('p',(source_outcomes_changed ? 'source outcomes changed' : 'same source outcomes') + ' · ' +
        (output.changed ? 'first changed output row ' + (output.first_changed_row + 1) : 'same output rows')),
      button('change details',() => evidence(response.changes)));
  }
  if (result.relations) {
    const {status,scopes,conflicting_reports} = result.relations;
    summary.append(element('p',status + ' · ' + scopes + ' scopes · ' + conflicting_reports + ' conflicting reports',
      status === 'reported' ? '' : 'warning'),element('small',result.relations.authority));
  }
  if (result.overlap) {
    const {definite,possible,unknown,unrelated,disjoint,basis,anchor} = result.overlap;
    summary.append(element('p',definite + ' definite · ' + possible + ' possible · ' + unknown +
      ' unknown · ' + unrelated + ' unrelated clocks · ' + disjoint + ' disjoint'),
      element('small',basis),button('open reference span',() => query({id:anchor._recording,
        revision:response.revision,query:{op:'rows',where:{_row:anchor._row}}})));
  }
  if (response.provisional) summary.append(element('p',
    response.subjects?.some(item => item.status === 'restricted') ?
      'provisional · restricted view of the permitted evidence' :
      'provisional · sources may still publish data','warning'));
  if (response.subjects?.length > 1) {
    for (const member of response.subjects) {
      summary.append(button(short(member.id) + ' · ' + member.status,() => evidence(member)));
    }
  }
  if (response.summary) {
    for (const source of response.summary.sources ?? []) {
      const badge = button(source.id + ' · ' + source.status + ' · coverage ' + source.coverage,() => evidence(source));
      if (source.status !== 'complete' || source.gaps?.length) badge.classList.add('warning');
      summary.append(badge);
    }
    for (const check of response.summary.checks ?? []) {
      summary.append(button(check.name + (check.passed ? ' · passed' : ' · failed'),() => evidence(check),
        check.passed ? '' : 'warning'));
    }
    if (response.summary.coverage) summary.append(element('p','recording coverage · ' + response.summary.coverage));
    const detail = element('details');
    detail.append(element('summary','source outcomes and checks'),element('pre',json(response.summary,true)));
    detail.open = ['failed','partial','uncertain'].includes(response.status);
    summary.append(detail);
  }
  if (result.untimed) summary.append(button('include untimed rows', () => query({...selection,cursor:undefined,query:{...input.query,op:'rows'}})));
  const chart = $('chart');
  chart.replaceChildren();
  if (input.query.op === 'timeline') {
    timeline(chart,rows,evidence,(interval,track) =>
      query({...selection,cursor:undefined,query:{...input.query,track,interval}}), input.query.interval);
  }
  if (input.query.op === 'paths') {
    const choose = flame(chart,rows,result.total,evidence,changes => query({...selection,cursor:undefined,query:{...input.query,...changes}}));
    return table(rows,choose);
  }
  table(rows);
}

async function query(input,back = false,signal) {
  $('follow').checked = false;
  const turn = ++browsing;
  const response = await api('query',input,signal);
  if (turn !== browsing) return;
  notify();
  if (selection && !back) stack.push(selection);
  if (back) stack.pop();
  renderQuery(input,response);
}

function selectedQuery() {
  const query = parse($('criteria').value);
  query.op = $('view').value;
  if (query.op !== 'exact_count') delete query.completion;
  if (query.op !== 'relations') for (const key of ['from','to','node','relation_scope']) delete query[key];
  if (query.op !== 'overlap') delete query.anchor;
  const measure = $('measure').value.trim();
  if (measure) query.measure = measure;
  else delete query.measure;
  return {...selection,id:selection?.id ?? subject.id,source:$('source').value || undefined,query,cursor:undefined};
}

function edit(name,initial = {}) {
  const op = catalog.find(o => o.name === name);
  if (!op) throw Error('operation unavailable');
  const input = structuredClone(initial);
  if (name === 'preview' && !input.plan) input.plan = {mode:'launch',argv:[]};
  if (name === 'knowledge' && !input.category) input.category = 'question';
  if (name === 'compare_saved' && !input.method) input.method = {field:'value',summary:'median'};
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
  if (name === 'export') $('explanation').textContent += input.artifact ?
    '. copies all bytes of the original file, including data outside the selection.' :
    '. copies every observation and retained original in this recording, including data outside the selection.';
  $('arguments').value = json(input,true);
  editorFields(name,input,latest,allowed('discover') ? args => api('discover',args) : null,op.inputSchema);
  $('structured').open = !$('fields').childElementCount || ['query','save','inspect','save_inspection','control','compare_saved','save_comparison','relevance'].includes(name);
  if (name === 'control') {
    const effects = {stop:'stop observation or end the experiment. released work can continue. an owned program still in preparation may be terminated.',
      terminate:'terminate the owned workload and end observation.',
      save:'save this interval as a recording. collection continues.',
      pause:'finish admitted work including warmups. pause before the next eligible position until resumed or timed out.',
      stop_admission:'finish admitted work including warmups and admit no further trials.',
      cancel:'cancel this active owned trial. this may terminate its workload.'};
    $('explanation').textContent = effects[input.action] ?? op.description;
  }
  $('issue').textContent = '';
  hide('new-key',!input.request);
  show('schema', op.inputSchema);
  if (!$('editor').open) $('editor').showModal();
}

function inspectFile(input,response,actions,rows) {
  const summary = $('summary');
  const {inspection:proof,retention,result,sha256} = response;
  summary.append(element('p','temporary view · ' + input.path + ' · ' + input.format + ' · ' + response.size + ' bytes · sha256 ' + sha256),
    element('p','import copies all bytes, including data outside this selection · available to ' + retention.access));
  analysisSummary(summary,result);
  if (proof) {
    summary.append(element('p',proof.members + ' matching observations across all pages · ' + proof.outside + ' outside this selection'));
    if (proof.selected_unavailable) summary.append(element('p','selected rows alone cannot be saved · ' + proof.selected_unavailable));
    if (allowed('save_inspection') && project) {
      const review = retention => edit('save_inspection',{project,path:input.path,inspection:proof,retention});
      actions.append(button('save with original',() => review('original')));
      if (!proof.selected_unavailable) actions.append(button('save selected rows only',() => review('selected')));
    }
  } else summary.append(element('p','temporary only · ' + response.save_unavailable));
  if (allowed('import')) actions.append(button('review import', () => edit('import',{path:input.path,format:input.format,sha256})));
  const base = {...input,sha256,query:{...input.query}};
  delete base.cursor;
  const change = changes => edit('inspect',{...base,query:{...base.query,...changes}});
  actions.append(button('change file query',() => change({})));
  if (response.cursor) actions.append(button('next page',() =>
    execute('inspect',{...base,cursor:response.cursor})));
  function inspect(row) {
    evidence(row);
    if (!allowed('read_inspection') || !rows.includes(row)) return;
    const read = index => edit('read_inspection',{path:input.path,format:input.format,
      sha256,decoded:response.decoded,index,pointer:''});
    if (Number.isSafeInteger(row._index)) {
      $('links').append(button('read field bytes',() => read(row._index)));
    } else {
      analysisInputs($('links'),row,base.query,result,
        query => execute('inspect',{...base,query}), ref => Number.isSafeInteger(ref._index) &&
          button('file observation ' + ref._index,() => read(ref._index)));
    }
  }
  if (base.query.op === 'timeline') timeline($('chart'),rows,inspect,(interval,track) =>
    change({interval,track}),base.query.interval);
  if (base.query.op === 'paths') return flame($('chart'),rows,result.total,inspect,change);
  return inspect;
}

async function execute(name,input,signal) {
  if (name === 'query' && input.id === selection?.id) {
    input.query ??= {};
    return query(input,false,signal);
  }
  const turn = ++browsing;
  const response = await api(name,input,signal);
  if (turn !== browsing) return;
  clear();
  if (name === 'init') {
    notify('project created');
    return refresh();
  }
  if (name === 'reevaluate') {
    $('title').textContent = 'reevaluation · ' + short(input.id);
    renderQuery(response.input,{...response.answer,changes:response.changes,reevaluation:input.id});
    $('actions').append(button('previous assessment',() => openItem(input.id,response.revision)));
    return;
  }
  if (name === 'query') {
    input.query ??= {};
    $('title').textContent = 'selection · ' + input.id;
    renderQuery(input,response);
    return;
  }
  page = response;
  $('title').textContent = name + ' · ' + (response.status ?? response.id ?? 'result');
  show('raw',response);
  evidence(response,['get','wait'].includes(name) ? 'project' : undefined);
  const actions = $('actions');
  if (name === 'preview') {
    if (response.admissible && allowed('record')) actions.append(button('review recording', () => edit('record',{plan:input.plan,preview:response})));
    actions.append(button('edit plan',() => edit('preview',input)));
  }
  if (name === 'schedule' && allowed('experiment')) actions.append(button('review experiment', () => edit('experiment',{...input,preview:response})));
  if (name === 'compare_saved') {
    actions.append(button('edit comparison',() => edit('compare_saved',input)));
    if (allowed('save_comparison')) actions.append(button('save comparison',() => edit('save_comparison',{...input,revision:response.revision})));
  }
  if (name === 'relevance') {
    const summary = $('summary');
    if (input.revision) {
      summary.append(element('p','historical assessment · later corrections and withdrawals may change this result','warning'));
      actions.append(button('check latest relevance',() => execute(name,{...input,revision:undefined})));
    }
    summary.append(element('h3',response.assessment + ' · ' + response.purpose + ' · ' + response.target),
      element('p',response.basis + ' at ' + short(response.revision)));
    if (response.reason) summary.append(element('p',response.reason,'warning'));
    for (const key of ['missing','blocked','matched']) {
      if (response[key]?.length) summary.append(element('p',key + ' · ' + response[key].join(', '),
        key === 'matched' ? '' : 'warning'));
    }
    for (const {key,before,after} of response.changed ?? []) {
      summary.append(element('p',key + ' · ' + json(before) + ' → ' + json(after),'warning'));
    }
    for (const issue of response.review.issues) {
      summary.append(button(issue.issue + ' · ' + short(issue.item?.id ?? issue.id),() => evidence(issue),'warning'));
      if (issue.item?.id && issue.cited_version) summary.append(button('open cited premise ' + short(issue.item.id),
        () => openItem(issue.item.id,issue.cited_version)));
    }
    for (const premise of response.review.premises ?? []) {
      summary.append(button(premise.facts.assessment + ' · ' + short(premise.id),() => evidence(premise)));
    }
    actions.append(button('open cited version',() => openItem(input.id,response.item.version)),
      button('change requirements',() => edit(name,input)));
    if (allowed('knowledge')) actions.append(button('save assessment',() => edit('knowledge',{
      category:'assessment',links:[input.id],versions:{[input.id]:response.item.version},
      details:{assessment:response,request:input}
    })));
  }
  if (name === 'remove_preview' && allowed('remove')) {
    const label = response.artifact ? 'remove original only' : 'remove item';
    $('summary').append(element('h3',label),element('p',response.affected.length + ' dependent items'));
    for (const file of response.originals) $('summary').append(element('p',file.format + ' · ' +
      file.size + ' bytes · sha256 ' + file.sha256));
    if (response.retained) $('summary').append(element('p',response.retained,'warning'));
    for (const id of response.affected) $('summary').append(button('review ' + short(id),() => openItem(id,response.versions[id])));
    actions.append(button('review removal', () => edit('remove',{id:input.id,preview:response})));
  }
  if (response.id && name !== 'remove' && allowed('get')) actions.append(button('open ' + short(response.id),() => openItem(response.id)));
  if (['read','read_inspection'].includes(name) && response.offset === 0 && response.next_offset == null) {
    const bytes = Uint8Array.from(atob(response.base64),ch => ch.charCodeAt(0));
    $('summary').append(element('p',(input.pointer || 'whole observation') + ' · ' + response.size + ' bytes'),
      element('pre',new TextDecoder().decode(bytes)));
  }
  if (['read','read_inspection','original'].includes(name) && response.next_offset != null) {
    actions.append(button('next bytes',() => execute(name,{...input,revision:response.revision,offset:response.next_offset})));
  }
  const rows = response.rows ?? response.result?.rows;
  if (name === 'save_inspection') {
    const retained = response.retained;
    $('summary').append(element('p',response.members + ' selected · ' + retained.rows + ' retained · ' +
      retained.omitted + ' omitted · ' + response.interpretation + ' interpretation'),
      element('p',retained.original ? 'original retained · ' + retained.original.size + ' bytes' : retained.external));
    actions.append(button('open recording',() => openItem(response.recording)));
  }
  if (Array.isArray(rows)) {
    const choose = name === 'inspect' ? inspectFile(input,response,actions,rows) : undefined;
    table(rows,choose);
  } else if (name === 'related' || name === 'changes') {
    $('summary').append(element('p',response.scope + ' · ' + response.total + ' items through ' + response.revision));
    if (name === 'related') {
      table(response.items.map(({direction,item,cited_version}) => ({direction,...item,cited_version})),
        row => {
          evidence(row);
          if (row.version) $('links').append(button('open related item',() => openItem(row.id,response.revision)));
          const cited = row.direction === 'outgoing' ? row.id : input.id;
          if (row.cited_version) $('links').append(button('open cited version',() => openItem(cited,row.cited_version)));
        });
      if (input.revision) actions.append(button('latest related work',() => execute(name,{id:input.id})));
    } else {
      if (input.id) $('summary').append(element('p','changes to ' + input.id));
      table(response.items, row => {
        if (row.kind === 'removal') return evidence(row);
        if (row.kind === 'observation') return query({id:row.id,revision:row.revision,query:{op:'rows',where:{_row:row.row}}});
        return openItem(row.id,row.revision);
      });
    }
    if (response.cursor) actions.append(button('next page',() =>
      execute(name,{...input,cursor:response.cursor})));
    actions.append(button('refresh changes',() => execute('changes',{id:input.id,from:response.revision})));
  } else if (name === 'history') {
    table(response.items, item => openItem(item.id,item.version));
    if (response.next_offset != null) actions.append(button('next page',() =>
      execute('history',{...input,revision:response.revision,offset:response.next_offset})));
  } else if (name === 'sdk') {
    const summary = $('summary');
    summary.append(element('h3',response.language + ' · version ' + response.version),
      element('p',response.instructions),
      element('p','reading this bundle creates no files. prepare the example in a new directory before previewing the plan.'));
    summary.append(element('h3','bundle SHA-256'),element('pre',response.bundle_sha256));
    if (response.prepare) summary.append(element('h3','preparation arguments'),element('pre',json(response.prepare,true)));
    if (response.build) summary.append(element('h3','build arguments'),element('pre',json(response.build,true)));
    if (response.catalog_build) summary.append(element('h3','optional counter catalog'),
      element('p',response.catalog_usage), element('pre',json(response.catalog_build,true)));
    if (response.plan) {
      summary.append(element('h3','recording plan'),element('pre',json(response.plan,true)));
      if (allowed('preview')) actions.append(button('prepare preview',() => edit('preview',{plan:response.plan})));
    }
    if (response.verification?.length) {
      summary.append(element('h3','verify the recording'),
        element('p','replace <recording-id> with the ID returned by record. check each source separately.'));
      for (const read of response.verification) {
        summary.append(element('p',read.check),element('pre',json(read.arguments,true)));
        if (allowed('query')) summary.append(button('prepare query for ' + read.arguments.source,
          () => edit('query',read.arguments)));
      }
    }
    for (const [name,source] of Object.entries(response.files ?? {})) {
      const entry = element('details');
      entry.append(element('summary',name),button('copy ' + name,() => copy(source,name)),element('pre',source));
      $('results').append(entry);
    }
    actions.append(button('change language',() => edit('sdk',input)));
  } else if (name === 'discover') {
    const plan = allowed('preview') ? plan => edit('preview',{plan}) : null;
    const showSources = discovery($('summary'),$('results'),response,input,args => execute('discover',args),plan);
    evidence(response.host);
    actions.append(button('sources',showSources),button('host inventory',() => evidence(response.host)),
      button('devices',() => evidence(response.gpu)));
    if (response.targets.processes) actions.append(button('running processes',() =>
      table(response.targets.processes,plan ? item => plan({mode:'attach',pid:item.pid,lifetime:item.lifetime}) : evidence)));
    if (allowed('browser_contexts') && response.targets.processes) {
      actions.append(button('choose a Chromium process',() =>
        table(response.targets.processes,({pid,lifetime}) => edit('browser_contexts',{pid,lifetime}))));
    }
  } else if (name === 'browser_contexts' || (name === 'get' && response.kind === 'inspection')) {
    browserChoices(response);
  } else if (name === 'preview') {
    $('summary').append(element('h3',response.admissible ? 'available for review' : 'blocked'),
      element('p',response.mode + ' · preparation deadline ' + response.preparation_ms + ' ms · interval ' + response.interval_ms + ' ms'));
    if (response.rolling) {
      const {max_rows,max_bytes} = response.rolling;
      $('summary').append(element('h3','rolling history · up to ' + max_rows + ' rows or ' + max_bytes + ' bytes'),
        element('p','the oldest rows expire at either limit. save an interval before analysis. stopping observation discards unsaved history.','warning'));
      for (const source of response.sources) {
        if (!source.available || !source.monitoring) continue;
        const {metrics,counters,updates} = source.monitoring;
        const names = counters ? [] : Object.entries(metrics).map(([name,unit]) => name + ' (' + unit + ')');
        $('summary').append(element('p',[source.id,...names,updates].join(' · ')));
        for (const counter of counters ?? []) {
          $('summary').append(element('p',counter.name + ' (' + counter.unit + ') · ' + counterScope(counter)));
        }
      }
    }
    $('summary').append(element('pre',json(response.effects,true)));
    for (const source of response.sources) {
      const conversion = source.conversion;
      if (conversion) $('summary').append(element('h3',source.id + ' · ' + conversion.effect),
        element('pre',json({executable:conversion.tool.path,arguments:conversion.args,
          startup_settings:conversion.startup_settings},true)));
    }
    table(response.sources);
  } else if (name === 'schedule') {
    table(response.trials);
  } else $('results').append(element('pre',json(response,true)));
  if (catalog.find(op => op.name === name).effect !== 'read') await refresh();
}

$('find').onsubmit = event => {event.preventDefault(); search = $('search').value.trim(); refresh();};
$('open').onclick = () => {
  const ref = $('search').value.trim();
  if (ref.startsWith('{')) {
    const citation = parse(ref);
    if (citation.project !== project) throw Error('this citation belongs to a different project');
    if (citation.query) return execute('query',citation);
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
  refresh({keepHistory:true});
};
$('source').onchange = $('view').onchange = $('measure').oninput = () => {
  freeze();
  hide('delivery-help',$('view').value !== 'exact_count');
  if (['overlap','exact_count'].includes($('view').value)) $('expression').open = true;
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
  if ($('monitor').checked) refresh({keepHistory:true});
  else {
    freeze();
    if (rolling) renderRolling('monitor paused');
    else $('live').prepend(element('p','monitor paused · displayed readings are stale','warning'));
  }
};
$('apply').onclick = () => query(selectedQuery()).catch(error => notify(error.message,true));
$('members').onclick = () => edit('query',selectedQuery());
$('update').onclick = () => query({...selectedQuery(),revision:undefined});
$('save').onclick = () => {
  freeze();
  const {id,source,revision,query,also,artifact} = selection;
  if (page?.reevaluation) edit('save_reevaluation',{id:page.reevaluation,revision,query});
  else edit('save',{id,source,revision,query,also,artifact});
};
$('copy-query').onclick = () => copy({...selection,project});
$('more').onclick = () => query({...selection,cursor:page.cursor});
$('previous').onclick = () => query(stack.at(-1),true);
$('operations').onclick = () => edit(allowed('status') ? 'status' : catalog[0].name);
for (const b of document.querySelectorAll('[data-op]')) b.onclick = () => edit(b.dataset.op);
$('operation').onchange = () => edit($('operation').value);
$('arguments').oninput = () => {
  try {
    const op = catalog.find(o => o.name === $('operation').value);
    editorFields(op.name,parse($('arguments').value),latest,allowed('discover') ? args => api('discover',args) : null,op.inputSchema);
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
let submission;
function releaseEditor() {
  submission = undefined;
  $('submit').disabled = false;
  $('operation').disabled = false;
}
function recoverRequest({name,input}) {
  if (!input?.request || !$('waiting')) return;
  const line = element('div',null,'tools');
  line.append(element('span',name + ' · outcome unknown · request ' + input.request));
  if (allowed('request')) line.append(button('look up request',() => execute('request',{request:input.request})));
  line.append(button('review submitted inputs',() => edit(name,input)),button('dismiss',() => line.remove()));
  $('waiting').append(line);
}
function leaveEditor() {
  if (!submission) return;
  // Closing the interaction cannot undo an effect already sent to the server.
  submission.controller.abort();
  recoverRequest(submission);
  releaseEditor();
}
$('editor').oncancel = leaveEditor;
$('close').onclick = () => { leaveEditor(); $('editor').close(); };
$('command').onsubmit = async event => {
  event.preventDefault();
  if (submission) return;
  const name = $('operation').value;
  const job = submission = {name,controller:new AbortController()};
  const {signal} = job.controller;
  $('submit').disabled = true;
  $('operation').disabled = true;
  try {
    const input = parse($('arguments').value);
    if (!input || typeof input !== 'object' || Array.isArray(input)) throw Error('expected a JSON object');
    if (typeof input?.title === 'string' && !input.title.trim()) throw Error('enter a title');
    if (name === 'remove') {
      const impact = await api('remove_preview',{id:input.id,artifact:input.preview?.artifact},signal);
      if (signal.aborted) return;
      if (json(impact) !== json(input.preview)) {
        edit('remove',{...input,preview:impact,request:crypto.randomUUID()});
        throw Error('review the current removal impact and submit again');
      }
    }
    if (name === 'remove' && !confirm(input.preview.artifact ?
      'remove only the reviewed original bytes and keep decoded observations and saved results?' :
      'remove the reviewed item and invalidate the listed dependencies?')) return;
    if (name === 'wait') {
      releaseEditor();
      $('editor').close();
      const pending = new AbortController();
      const line = element('div',null,'tools');
      line.append(element('span','following ' + input.id),button('end wait',() => pending.abort()));
      $('waiting').append(line);
      try {
        await execute(name,input,pending.signal);
      } catch (e) {
        if (!pending.signal.aborted) throw e;
        notify('stopped following ' + input.id + '. work continues independently');
      } finally {
        line.remove();
      }
      return;
    }
    if (input.request && catalog.find(op => op.name === name).effect !== 'read') {
      job.input = input;
      notify('request ' + input.request + ' · use request to recover a lost reply');
    }
    await execute(name,input,signal);
    if (submission === job) $('editor').close();
  } catch (error) {
    if (signal.aborted) return;
    // Fetch rejects with TypeError on transport failure. A truncated response
    // can instead reach JSON parsing before the loss is detected.
    if (error instanceof TypeError || error instanceof SyntaxError) recoverRequest(job);
    if (submission === job) $('issue').textContent = error.message;
    notify(error.message,true);
  } finally {
    if (submission === job) releaseEditor();
  }
};
window.addEventListener('error',e => notify(e.message,true));
window.addEventListener('unhandledrejection',e => notify(e.reason.message,true));

const info = await api('catalog');
scope = info.scope;
restricted = info.restricted;
catalog = info.operations;
if (restricted) $('view').querySelector('[value="exact_count"]').remove();
hide('save',!allowed('save'));
hide('operations',!catalog.length);
hide('find',!allowed('status'));
hide('refresh',!allowed('status'));
for (const button of document.querySelectorAll('[data-op]')) button.hidden = !allowed(button.dataset.op);
projectPath = info.project;
$('project').textContent = projectPath;
if (!allowed('status')) notify('browsing is unavailable for this access policy');
for (const op of catalog) $('operation').append(new Option(op.name + ' · ' + op.effect,op.name));
await refresh();
setInterval(() => {
  if (!$('monitor')) return;
  if ($('monitor').checked && project) refresh({keepHistory:true});
  else if (restricted) api('check_access').catch(error => notify(error.message,true));
},2500);
