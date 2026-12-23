import {button,element,json} from './charts.js';
import {settings,removeSettings} from './settings.js';

function filters(inventory, initial, apply, includeMode) {
  const bar = element('div',null,'tools source-filters');
  const request = {...initial};
  function add(key,label,values) {
    const field = element('label',label);
    const choice = element('select');
    choice.append(new Option('any',''));
    for (const value of values) choice.append(new Option(value,value));
    choice.value = request[key] ?? '';
    choice.onchange = () => {
      if (choice.value) request[key] = choice.value;
      else delete request[key];
      if (!includeMode) apply(request);
    };
    field.append(choice);
    bar.append(field);
    return choice;
  }
  add('runtime','runtime',inventory.runtimes);
  add('observation','observation',inventory.observations);
  if (includeMode) {
    const mode = add('mode','start mode',['launch','prepared','attach']);
    const process = element('select');
    process.append(new Option('any process',''));
    const targets = inventory.targets.processes ?? [];
    for (const item of targets) {
      process.append(new Option(item.pid + ' · ' + item.image, String(item.pid)));
    }
    process.value = request.pid == null ? '' : String(request.pid);
    process.onchange = () => {
      const selected = targets.find(item => String(item.pid) === process.value);
      if (selected) {
        request.pid = selected.pid;
        request.lifetime = selected.lifetime;
        request.mode = mode.value = 'attach';
      } else {
        delete request.pid;
        delete request.lifetime;
      }
    };
    mode.addEventListener('change',() => {
      if (mode.value !== 'attach') {
        process.value = '';
        process.onchange();
      }
    });
    const field = element('label','running process');
    field.append(process);
    bar.append(field);
    if (request.source) bar.append(element('span','source · ' + request.source));
    bar.append(button('apply filters',() => apply({...request})),button('clear filters',() => apply({})));
  }
  return bar;
}

function hostSummary({host,effects}) {
  const line = element('div',null,'host-summary');
  line.append(element('strong',host.os + ' · ' + host.architecture),
    element('span',host.logical_parallelism == null ? 'parallelism unknown' : host.logical_parallelism + ' logical CPUs available'),
    element('span',host.ci ? 'CI environment' : 'CI flag absent'),
    element('small',effects));
  return line;
}

// Use the server's classification in both views. A candidate still needs
// target-specific admission in preview and access at acquisition.
function sources(inventory,control) {
  const list = element('div',null,'source-list');
  const count = inventory.sources.length;
  list.append(element('h3',count ? 'matching sources · ' + count : 'no matching sources'));
  function append(source,blocked) {
    const item = element('article');
    const head = element('div',null,'tools');
    head.append(element('strong',source.id),element('span',source.modes.join(' · ')));
    if (!blocked && control) head.append(control(source));
    item.append(head);
    if (blocked) item.append(element('p',source.reason,'warning'));
    item.append(element('p',source.scope));
    const more = element('details');
    more.append(element('summary','setup and limits · ' + source.id),
      element('p',source.setup),element('p',source.permissions + ' · ' + source.access),
      element('p',source.timing),
      element('p',[source.delivery,source.format,source.rolling ? 'rolling available' : 'no rolling history','overhead ' + source.overhead].join(' · ')),
      element('small','observations · ' + source.observations.join(', ')));
    if (source.plan_fields.length) more.append(element('small','plan fields · ' + source.plan_fields.join(', ')));
    if (source.monitoring) {
      const labels = Object.entries(source.monitoring.metrics).map(([name,unit]) => name + ' (' + unit + ')');
      more.append(element('small','live monitoring · ' + [...labels,source.monitoring.updates,source.monitoring.selection].filter(Boolean).join(' · ')));
    }
    if (source.defaults) more.append(element('small','defaults'),element('pre',json(source.defaults,true)));
    if (source.heap_fields) more.append(element('pre',json(source.heap_fields,true)));
    if (source.choices) more.append(element('pre',json(source.choices,true)));
    item.append(more);
    list.append(item);
  }
  for (const candidate of inventory.sources) append(candidate,false);
  if (inventory.alternatives.length) {
    list.append(element('h3','blocked alternatives · ' + inventory.alternatives.length));
    for (const alternative of inventory.alternatives) append(alternative,true);
  }
  return list;
}

export function discovery(summary,results,inventory,input,apply,plan) {
  summary.append(hostSummary(inventory),filters(inventory,input,apply,true),
    element('p',inventory.platform_checks + '. preview checks the source combination.'));
  const limits = element('details');
  if (inventory.targets.attach) {
    const modules = element('details');
    modules.append(element('summary','executable mappings · ' + inventory.targets.target),
      element('small',inventory.targets.module_coverage),element('pre',json(inventory.targets.modules,true)));
    summary.append(modules);
  }
  limits.append(element('summary','unavailable capabilities'),element('p',inventory.unimplemented.join(', ')));
  summary.append(limits);
  if (inventory.rolling) {
    const rolling = element('details');
    rolling.append(element('summary','rolling limits and saves'),element('p',inventory.rolling.monitor),
      element('p',inventory.rolling.save),element('pre',json(inventory.rolling,true)));
    summary.append(rolling);
  }
  const show = () => results.replaceChildren(sources(inventory,plan && (source =>
    button('plan with ' + source.id,() => {
      const mode = inventory.targets.attach?.mode ?? input.mode ?? (source.modes.includes('launch') ? 'launch' : source.modes[0]);
      plan({mode,sources:[source.id],...(mode === 'attach' ? inventory.targets.attach : {argv:[]})});
    }))));
  show();
  return show;
}

export function sourceChooser(parent,plan,mode,change,discover,schema) {
  const panel = element('section',null,'source-chooser');
  const header = element('div');
  const selection = element('div',null,'tools chosen-sources');
  const options = element('div',null,'source-settings');
  const results = element('div');
  const message = element('p');
  message.setAttribute('role','status');
  const choose = button('choose sources on this machine',() => {
    choose.hidden = true;
    panel.hidden = false;
    load();
  });
  panel.hidden = true;
  panel.append(header,selection,options,message,results);
  parent.append(choose,panel);

  const catalog = new Map();
  const identifier = item => item.id ?? item;
  function setRole(id,role) {
    const next = [...(plan.sources ?? [])];
    const index = next.findIndex(item => identifier(item) === id);
    const value = role === 'required' ? id : {id,optional:true};
    if (role === 'off') {
      if (index < 0) return;
      next.splice(index,1);
      removeSettings(id,change);
    } else if (index < 0) next.push(value);
    else next[index] = value;
    change('sources',next.length ? next : undefined);
    displaySelection();
  }
  function displaySelection() {
    selection.replaceChildren(element('strong','in plan'));
    if (plan.sources == null) selection.append(element('span','process by default until a source is selected'));
    else if (!plan.sources.length) selection.append(element('span','no sources selected'));
    for (const item of plan.sources ?? []) {
      const id = identifier(item);
      const remove = button(id + (item.optional ? ' · optional' : ' · required') + ' ×',() => setRole(id,'off'));
      remove.setAttribute('aria-label','remove ' + id);
      selection.append(remove);
    }
    for (const picker of results.querySelectorAll('select')) {
      const entry = plan.sources?.find(item => identifier(item) === picker.name);
      picker.value = entry ? (entry.optional ? 'optional' : 'required') : 'off';
    }
    settings(options,inventory,new Set((plan.sources ?? []).map(identifier)),plan,change,schema,catalog,discover);
  }
  function role(source) {
    const picker = element('select');
    picker.name = source.id;
    picker.setAttribute('aria-label',source.id);
    for (const value of ['off','required','optional']) picker.append(new Option(value,value));
    picker.onchange = () => setRole(source.id,picker.value);
    return picker;
  }

  let current = {}, revision = 0, inventory;
  async function load(request = current) {
    if (panel.hidden) return;
    const turn = ++revision;
    current = request;
    results.replaceChildren();
    message.textContent = 'checking local inventory…';
    try {
      const response = await discover({...request,mode:mode.value});
      if (turn !== revision || !panel.isConnected) return;
      inventory = response;
      for (const source of [...inventory.sources,...inventory.alternatives]) catalog.set(source.id,source);
      if (!header.childElementCount) header.append(hostSummary(inventory),filters(inventory,request,load,false));
      results.append(sources(inventory,role));
      displaySelection();
      message.textContent = inventory.sources.length + ' matching · ' + inventory.alternatives.length +
        ' blocked for ' + mode.value + '. filters keep your selections. preview checks the combination.';
    } catch (error) {
      if (turn !== revision || !panel.isConnected) return;
      message.textContent = error.message;
      results.append(button('retry discovery',() => load()));
    }
  }
  mode.addEventListener('change',() => load());
}
