import {button,element,json} from './charts.js';

// Only clear settings owned by a removed source. Duration applies to the whole plan.
export function removeSettings(id,change) {
  const keys = {
    hardware:['linux_events'], 'macos.instruments':['instruments','instruments_tables'],
    'chromium.page':['browser_context'], 'hotspot.jfr':['jfr_events','jfr_tool'],
    'coreclr.eventpipe':['eventpipe_providers','eventpipe_tool']
  };
  for (const key of Object.hasOwn(keys,id) ? keys[id] : []) change(key,undefined);
}

function control(group,label,value,update,tag = 'input') {
  const field = element('label',label);
  const box = element(tag);
  box.value = value ?? '';
  box.oninput = () => update(box.value);
  field.append(box);
  group.append(field);
  return box;
}

function chromium(parent,plan,change,schema) {
  parent.append(element('h3','selected Chromium document'),
    element('small','use an authorized browser PID and existing IPv4 loopback DevTools listener. the main document must match both IDs. recording can interrupt debugging and expose script URLs.','warning'));
  const context = {...plan.browser_context};
  const fields = schema.browser_context.properties;
  function identity(group,key,label) {
    const input = control(group,label,context[key],value => {
      context[key] = key === 'port' ? Number(value) : value;
      change('browser_context',context);
    });
    input.required = true;
    if (key === 'port') {
      Object.assign(input,{type:'number',min:fields.port.minimum,max:fields.port.maximum});
    } else {
      input.pattern = fields[key].pattern;
      input.placeholder = '32 uppercase hexadecimal characters';
      input.spellcheck = false;
    }
  }
  identity(parent,'port','DevTools port');
  identity(parent,'target','page target ID');
  identity(parent,'loader','document loader ID');
  const extra = element('div');
  const scope = control(parent,'profile context',null,value => {
    for (const key of ['frame','frame_loader','worker','follow_workers']) delete context[key];
    if (value === 'follow') context.follow_workers = true;
    change('browser_context',context);
    details();
  },'select');
  scope.append(new Option('main document','main'),new Option('nested frame','frame'),
    new Option('one dedicated worker','worker'),new Option('main document and dedicated workers','follow'));
  scope.value = context.follow_workers ? 'follow' : context.worker ? 'worker' : context.frame ? 'frame' : 'main';
  parent.append(extra);
  function details() {
    extra.replaceChildren();
    if (scope.value === 'frame') {
      identity(extra,'frame','nested frame ID');
      identity(extra,'frame_loader','frame loader ID');
      extra.append(element('small','use a child document visible in this page’s DevTools frame tree.'));
    }
    if (scope.value === 'worker') identity(extra,'worker','dedicated worker target ID');
    if (scope.value === 'worker' || scope.value === 'follow') {
      extra.append(element('small','enables page-local automatic attachment to dedicated workers, including workers from frames. other worker metadata can appear briefly. tracking includes up to eight workers.','warning'));
    }
  }
  details();
  const duration = control(parent,'recording duration in ms',plan.duration_ms,value =>
    change('duration_ms',value ? Number(value) : undefined));
  Object.assign(duration,{type:'number',min:100,max:30000,required:true,placeholder:'100 – 30000'});
  const files = control(parent,'recording inputs · one local path per line',plan.inputs?.join('\n'),value => {
    const paths = value.split('\n').filter(Boolean);
    change('inputs',paths.length ? paths : undefined);
  },'textarea');
  files.rows = 2;
  parent.append(element('small','optional. include generated scripts and external maps to retain matching source bytes. these inputs apply to the whole recording.'));
}

function jfrSettings(group,event,save) {
  // Nanoseconds can exceed Number.MAX_SAFE_INTEGER. Preserve whole values.
  const threshold = control(group,'threshold in ns',event.threshold_ns,update);
  const period = control(group,'period in ns',event.period_ns,update);
  threshold.inputMode = period.inputMode = 'numeric';
  threshold.pattern = '[0-9]+';
  period.pattern = '[0-9]*[1-9][0-9]*';
  const stack = control(group,'stack trace',null,update,'select');
  stack.append(new Option('default',''),new Option('on','true'),new Option('off','false'));
  stack.value = event.stackTrace == null ? '' : String(event.stackTrace);
  function update() {
    const conflict = threshold.value && period.value;
    period.setCustomValidity(conflict ? 'choose a threshold or a period' : '');
    for (const [key,box] of [['threshold_ns',threshold],['period_ns',period]]) {
      if (/^\d+$/.test(box.value)) event[key] = BigInt(box.value);
      else delete event[key];
    }
    if (stack.value) event.stackTrace = stack.value === 'true';
    else delete event.stackTrace;
    save();
  }
}

function managed(parent,plan,change,candidate,schema) {
  const jfr = candidate.id === 'hotspot.jfr';
  const [name,key,tool,label] = jfr ?
    ['JFR','jfr_events','jfr_tool','event'] :
    ['EventPipe','eventpipe_providers','eventpipe_tool','provider'];
  const defaults = candidate.defaults?.[key] ?? [];
  const max = schema[key].maxItems ?? 64;
  const entries = [...(plan[key] ?? [])];
  parent.append(element('h3',name + ' settings'),
    element('small',jfr ? 'explicit events change startup settings and the export filter. use exact names from your JFR configuration.' :
      'explicit providers replace the defaults. use a hexadecimal keyword mask and a level from 1 to 5.'));
  const toolPath = control(parent,name + ' converter path',plan[tool],value => change(tool,value || undefined));
  parent.append(element('small','leave empty for the native recording only. custom settings require a converter, which runs after exit.'));
  const list = element('div');
  const choices = element('datalist');
  choices.id = key;
  for (const entry of defaults) choices.append(new Option('',jfr ? entry : entry.name));
  function save() {
    change(key,entries.length ? entries : undefined);
  }
  function render() {
    list.replaceChildren();
    toolPath.required = entries.length > 0;
    add.disabled = entries.length >= max;
    entries.forEach((entry,index) => {
      const event = typeof entry === 'string' ? {name:entry} : {...entry};
      const group = element('div',null,'managed-entry');
      const update = () => { entries[index] = event; save(); };
      const title = control(group,label + ' name',event.name,value => {event.name = value; update();});
      title.required = true;
      title.setAttribute('list',key);
      if (jfr) jfrSettings(group,event,update);
      else {
        const mask = control(group,'keywords',event.keywords,value => {event.keywords=value; update();});
        mask.required = true;
        mask.pattern = '0x[0-9A-Fa-f]{1,16}';
        const level = control(group,'level',event.level,value => {event.level=Number(value); update();});
        Object.assign(level,{type:'number',min:1,max:5,required:true});
      }
      group.append(button('remove ' + label,() => { entries.splice(index,1); save(); render(); }));
      list.append(group);
    });
  }
  const add = button('add ' + label,() => {
    entries.push({name:''});
    save();
    render();
    list.lastChild.querySelector('input').focus();
  });
  const info = element('details');
  info.append(element('summary',name + ' defaults'),element('pre',json(candidate.defaults,true)));
  parent.append(info,choices,list,add);
  render();
}

export function settings(parent,inventory,selected,plan,change,schema,catalog) {
  parent.replaceChildren();
  if (selected.has('chromium.page')) chromium(parent,plan,change,schema);
  for (const id of ['hotspot.jfr','coreclr.eventpipe']) {
    if (selected.has(id) && catalog.has(id)) managed(parent,plan,change,catalog.get(id),schema);
  }
  if (selected.has('macos.instruments') && inventory.host.os === 'macos') {
    const candidate = catalog.get('macos.instruments');
    const choices = candidate?.choices?.instruments ?? schema.instruments.enum;
    const label = element('label','Instruments mode');
    const choice = element('select');
    for (const value of choices) choice.append(new Option(value,value));
    choice.value = plan.instruments ?? 'time';
    choice.onchange = () => change('instruments',choice.value);
    label.append(choice);
    parent.append(label,element('small','Instruments retains raw command lines. extra tables or modes other than time can capture shared activity.','warning'));
    const tables = control(parent,'additional Instruments tables · one schema name per line',
      plan.instruments_tables?.join('\n'),value => {
        const names = value.split('\n').filter(Boolean);
        const max = schema.instruments_tables.maxItems;
        tables.setCustomValidity(names.length > max ? 'choose up to ' + max + ' tables' :
          new Set(names).size !== names.length ? 'duplicate table' : '');
        change('instruments_tables',names.length ? names : undefined);
      },'textarea');
    tables.rows = 2;
    tables.placeholder = 'use exact names from the Instruments table of contents';
  }
  const events = inventory.host.profile_sources?.events;
  if (selected.has('hardware') && inventory.host.os === 'linux' && events?.length) {
    const group = element('fieldset');
    group.append(element('legend','Linux hardware events'),
      element('small','leave all unchecked for the default counters. choosing events replaces the defaults.'));
    for (const event of events) {
      const label = element('label');
      const box = element('input');
      box.type = 'checkbox';
      box.checked = plan.linux_events?.includes(event.name) ?? false;
      box.onchange = () => {
        const next = new Set(plan.linux_events ?? []);
        if (box.checked) next.add(event.name);
        else next.delete(event.name);
        change('linux_events',next.size ? [...next] : undefined);
      };
      label.append(box,' ' + event.name);
      group.append(label);
    }
    parent.append(group);
  }
}
