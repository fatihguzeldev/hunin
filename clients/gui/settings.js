import {button,element,json} from './charts.js';

// Only clear settings owned by a removed source. Duration applies to the whole plan.
export function removeSettings(id,change) {
  const keys = {
    hardware:['linux_events'], 'linux.perf':['linux_sample'],
    'windows.etw':['etw_scope','etw_io','etw_pmcs'],
    'metal.compute':['gpu','metal_set'], 'cuda.events':['gpu'], 'macos.instruments':['instruments','instruments_tables'],
    'chromium.page':['browser_context'], 'hotspot.jfr':['jfr_events','jfr_tool','jfr_metadata'],
    'bun.cpu':['bun_scripts'],
    'node.memory':['node_heap_fields'],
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
}

function scripts(parent,plan,change) {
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
  let recorded = jfr && plan[key] === 'recorded';
  let metadata = jfr && plan.jfr_metadata === true;
  const entries = recorded ? [] : [...(plan[key] ?? [])];
  parent.append(element('h3',name + ' settings'),
    element('small',jfr ? 'explicit events change startup settings and the export filter. use exact names from your JFR configuration.' :
      'explicit providers replace the defaults. use a hexadecimal keyword mask and a level from 1 to 5.'));
  const toolPath = control(parent,name + ' converter path',plan[tool],value => change(tool,value || undefined));
  parent.append(element('small','leave empty for the native recording only. custom settings require a converter, which runs after exit.'));
  const list = element('div');
  if (jfr) {
    const scope = control(parent,'events to export',null,value => {
      recorded = value === 'recorded';
      save();
      render();
    },'select');
    scope.append(new Option('defaults or selected events','selected'),
      new Option('all recorded events · unchanged startup template','recorded'));
    scope.value = recorded ? 'recorded' : 'selected';
    const definitions = control(parent,'retain native field definitions',null,value => {
      metadata = value === 'yes';
      change('jfr_metadata',metadata || undefined);
      toolPath.required = metadata || recorded || entries.length > 0;
    },'select');
    definitions.append(new Option('no','no'),new Option('yes · also run jfr metadata after exit','yes'));
    definitions.value = metadata ? 'yes' : 'no';
  }
  const choices = element('datalist');
  choices.id = key;
  for (const entry of defaults) choices.append(new Option('',jfr ? entry : entry.name));
  function save() {
    change(key,recorded ? 'recorded' : entries.length ? entries : undefined);
  }
  function render() {
    list.replaceChildren();
    toolPath.required = metadata || recorded || entries.length > 0;
    add.disabled = recorded || entries.length >= max;
    if (recorded) {
      list.append(element('small','the full export can exceed the 64 MiB conversion limit. the original has its own retention limit.'));
      return;
    }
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

function linuxCounters(parent,profiles,plan,change,selected) {
  const entries = [...(plan.linux_events ?? [])];
  const devices = profiles.pmus?.devices ?? {};
  const pmus = Object.keys(devices).filter(name => devices[name].selectable);
  const names = element('datalist');
  names.id = 'linux-counter-names';
  const software = profiles.software_events ?? [];
  const all = [...profiles.events,...software];
  const identifiers = new Set(all.map(e => e.name));
  for (const pmu of pmus) {
    for (const name of Object.keys(devices[pmu].events)) {
      if (!/\.(unit|scale)$/.test(name)) identifiers.add(name);
    }
  }
  for (const name of identifiers) names.append(new Option('',name));
  const info = element('details');
  info.append(element('summary','native event definitions and CPU masks'),element('pre',json(profiles,true)));
  parent.append(names,info);

  function eventFields(group,entry,save) {
    const event = typeof entry === 'string' ? {name:entry} : {...entry};
    const title = control(group,'event name',event.name,value => {event.name=value; save(event);});
    title.required = true;
    title.setAttribute('list',names.id);
    const pmu = control(group,'CPU PMU',null,value => {
      if (value) event.pmu = value;
      else delete event.pmu;
      save(event);
    },'select');
    pmu.append(new Option('generic',''));
    for (const name of pmus) pmu.append(new Option(name,name));
    if (event.pmu && !pmus.includes(event.pmu)) pmu.append(new Option(event.pmu + ' · unavailable',event.pmu));
    pmu.value = event.pmu ?? '';
    const text = Object.entries(event.terms ?? {}).map(([key,value]) => key+'='+value).join(', ');
    const terms = control(group,'PMU fields',text,value => {
      const pairs = new Map();
      for (const part of value.trim() ? value.split(',') : []) {
        const pair = /^([\w.-]+)\s*=\s*(0[xX][0-9a-fA-F]+|\d+)$/.exec(part.trim());
        if (!pair || pairs.has(pair[1])) {
          terms.setCustomValidity('use unique field names with unsigned values');
          return;
        }
        pairs.set(pair[1],BigInt(pair[2]));
      }
      terms.setCustomValidity('');
      if (pairs.size) event.terms = Object.fromEntries(pairs);
      else delete event.terms;
      save(event);
    });
    terms.placeholder = 'event=0x3c, umask=1';
    return event;
  }

  if (selected.has('hardware')) {
    const group = element('fieldset');
    group.append(element('legend','Linux perf counters'),
      element('small','leave all unchecked for the default counters. choosing events replaces the defaults.'));
    const list = element('div');
    const save = () => change('linux_events',entries.length ? entries : undefined);
    const boxes = new Map();
    const nameOf = entry => entry.name ?? entry;
    function render() {
      list.replaceChildren();
      for (const [name,box] of boxes) box.checked = entries.some(e => nameOf(e) === name);
      entries.forEach((entry,index) => {
        const row = element('div',null,'managed-entry');
        const update = value => {
          entries[index] = value;
          for (const [name,box] of boxes) box.checked = entries.some(e => nameOf(e) === name);
          save();
        };
        const event = eventFields(row,entry,update);
        control(row,'counter group',event.group,value => {
          if (value) event.group = value;
          else delete event.group;
          update(event);
        }).placeholder = 'independent';
        const cpu = control(row,'logical CPU filter',event.cpu,value => {
          if (value) event.cpu = Number(value);
          else delete event.cpu;
          update(event);
        });
        Object.assign(cpu,{type:'number',min:0,max:2147483647,placeholder:'any CPU'});
        const filter = control(row,'privilege filter',null,value => {
          event.privilege_filter = value;
          update(event);
        },'select');
        for (const value of ['user','kernel','user_kernel']) filter.append(new Option(value,value));
        filter.value = event.privilege_filter ?? 'user';
        row.append(button('remove counter',() => {entries.splice(index,1); save(); render();}));
        list.append(row);
      });
    }
    for (const entry of all) {
      const {name} = entry;
      if (entry === software[0]) {
        group.append(element('h4','Software counters'),element('small','clocks include kernel time. switch and migration counters require a kernel or user_kernel filter.'));
      }
      const label = element('label');
      const box = element('input');
      box.type = 'checkbox';
      boxes.set(name,box);
      box.onchange = () => {
        if (box.checked) entries.push(name);
        else {
          for (let i = entries.length-1; i >= 0; --i) {
            if (nameOf(entries[i]) === name) entries.splice(i,1);
          }
        }
        save();
        render();
      };
      label.append(box,' ' + name);
      group.append(label);
    }
    parent.append(group,element('small','equal group names require simultaneous scheduling on one PMU with the same privilege filter. never scaled automatically.'),
      list,button('add native counter',() => { entries.push(''); save(); render(); list.lastChild.querySelector('input').focus(); }));
    render();
  }
  if (selected.has('linux.perf')) {
    const toggle = element('label');
    const hardware = element('input');
    hardware.type = 'checkbox';
    hardware.checked = plan.linux_sample != null;
    toggle.append(hardware,' sample a selected perf event');
    const details = element('div');
    parent.append(toggle,element('small','default samples use the software task clock. hardware overflow samples can compete with counting groups. software clocks and faults require precise_ip 0. scheduler events support counting only.'),details);
    function render() {
      details.replaceChildren();
      if (!hardware.checked) return;
      const sample = {...(plan.linux_sample ?? {event:'cycles',period:1000000})};
      const save = () => change('linux_sample',sample);
      eventFields(details,sample.event,event => {sample.event = event; save();});
      const period = control(details,'sampling period',sample.period,value => {
        if (/^\d+$/.test(value)) sample.period = BigInt(value);
        else delete sample.period;
        save();
      });
      Object.assign(period,{required:true,inputMode:'numeric',pattern:'[0-9]*[1-9][0-9]*'});
      details.append(element('small','use ns for sw_cpu_clock or sw_task_clock and event counts for all other selectors.'));
      const precision = control(details,'precise_ip',null,value => {sample.precise_ip = Number(value); save();},'select');
      for (let i=0; i<=3; i++) precision.append(new Option(String(i),String(i)));
      precision.value = String(sample.precise_ip ?? 0);
      return sample;
    }
    hardware.onchange = () => change('linux_sample',render());
    render();
  }
}

function gpuSettings(parent,plan,change,metal,inventory) {
  const limit = inventory?.replay?.limit ?? 32;
  const gpu = {...plan.gpu};
  const groups = gpu.passes?.map(pass => pass.join(', ')).join('\n') ?? plan.metal_set;
  parent.append(element('h3',metal ? 'Metal counter passes' : 'CUDA counter passes'));
  const text = control(parent,metal ? 'one Metal set per line' : 'one CUDA group per line',groups,update,'textarea');
  text.rows = 3;
  text.placeholder = metal ? 'timestamp' : 'comma-separated native metrics';
  if (metal) {
    const sets = new Set();
    for (const device of inventory?.metal?.devices ?? []) {
      const title = device.device + ' · registry ' + device.registry_id;
      const names = device.available_counter_sets.map(set => {
        if (device.stage_sampling) sets.add(set.name);
        return set.name + ' (' + set.counters.join(', ') + ')';
      });
      parent.append(element('small',title + (device.stage_sampling ? '' : ' · no stage sampling') +
        ' · ' + (names.join(' · ') || 'no counter sets reported')));
    }
    if (sets.size) {
      const add = control(parent,'append a Metal pass',null,name => {
        if (!name) return;
        text.value = [text.value.trim(),name].filter(Boolean).join('\n');
        add.value = '';
        update();
      },'select');
      add.append(new Option('choose a set',''));
      for (const name of sets) add.append(new Option(name,name));
    }
    parent.append(element('small','visible devices describe this host. the target checks access to each set before starting work.'));
  }
  const maximum = control(parent,'maximum GPU passes',gpu.max_passes ?? 1,update);
  Object.assign(maximum,{type:'number',min:1,max:limit,required:true});
  const label = element('label');
  const replay = element('input');
  replay.type = 'checkbox';
  replay.checked = gpu.allow_replay === true;
  replay.onchange = update;
  label.append(replay,' authorize GPU replay within this limit');
  const effects = element('small');
  parent.append(label,effects,element('small','each additional pass repeats the workload range with restored inputs. caches and clocks can change. review before launch.','warning'));
  function preview() {
    const passes = text.value.split('\n').map(line => line.trim()).filter(Boolean);
    const count = passes.length || 1;
    effects.textContent = count + (count === 1 ? ' pass' : ' passes') + ' · ' + (count-1) + ' additional executions';
    if (!passes.length) effects.textContent += metal ? ' · default timestamp set' : ' · CUDA activity only';
    text.setCustomValidity(count > 1 && !replay.checked ? 'authorize replay or select one pass' :
      count > Number(maximum.value) ? 'pass count exceeds the selected limit' : '');
    return passes;
  }
  function update() {
    const passes = preview();
    if (passes.length) gpu.passes = passes.map(line => metal ? [line] : line.split(',').map(s => s.trim()));
    else delete gpu.passes;
    gpu.max_passes = Number(maximum.value);
    gpu.allow_replay = replay.checked;
    if (plan.metal_set != null) change('metal_set',undefined);
    change('gpu',gpu);
  }
  preview();
}

function etw(parent,profiles,plan,change,schema) {
  const group = element('fieldset');
  group.append(element('legend','Windows kernel trace'),
    element('small','ETW records other processes, command lines and paths on this machine. counters cover the logical processor at each context switch.','warning'));
  const box = (label,checked) => {
    const field = element('label');
    const input = element('input');
    input.type = 'checkbox';
    input.checked = checked;
    field.append(input,' '+label);
    group.append(field);
    return input;
  };
  const scope = box('allow system-wide ETW recording',plan.etw_scope === 'system');
  scope.required = true;
  const io = box('include system file, disk and network activity',plan.etw_io === true);
  const info = element('details');
  info.append(element('summary','available source numbers and sampling intervals'),
    element('pre',json(profiles ?? {unavailable:'no local definitions'},true)));
  group.append(info);
  const limit = Math.min(schema.etw_pmcs.maxItems,profiles?.max_simultaneous_sources ?? Infinity);
  const counters = control(group,'processor counter source numbers',plan.etw_pmcs?.join(', '),value => {
    const ids = value.trim() ? value.split(',').map(v => v.trim()) : [];
    const values = ids.map(Number);
    counters.setCustomValidity(ids.some(v => !/^\d+$/.test(v) || Number(v)>schema.etw_pmcs.items.maximum) ?
      'enter unsigned source numbers separated by commas' : new Set(values).size !== ids.length ?
        'duplicate source' : ids.length > limit ? 'select up to '+limit+' counters' : '');
    change('etw_pmcs',ids.length && counters.validity.valid ? values : undefined);
  });
  counters.placeholder = 'optional · comma-separated, in requested order';
  const enable = () => { io.disabled = counters.disabled = !scope.checked; };
  scope.onchange = () => {
    change('etw_scope',scope.checked ? 'system' : undefined);
    if (!scope.checked) {
      io.checked = false;
      counters.value = '';
      counters.setCustomValidity('');
      change('etw_io',undefined);
      change('etw_pmcs',undefined);
    }
    enable();
  };
  io.onchange = () => change('etw_io',io.checked || undefined);
  enable();
  parent.append(group);
}

function nodeHeap(parent,plan,change,schema,discover) {
  parent.append(element('h3','main isolate heap statistics'));
  const names = () => fields.value.split('\n').map(v => v.trim()).filter(Boolean);
  const fields = control(parent,'one V8 heap field per line',plan.node_heap_fields?.join('\n'),update,'textarea');
  fields.rows = 3;
  fields.placeholder = 'leave empty for all statistics and the used_heap_size gauge';
  function update() {
    const values = names();
    const valid = new RegExp(schema.items.pattern);
    fields.setCustomValidity(new Set(values).size !== values.length ? 'duplicate field' :
      values.length > schema.maxItems || values.some(name => !valid.test(name)) ?
        'enter up to ' + schema.maxItems + ' native field names' : '');
    change('node_heap_fields',values.length ? values : undefined);
  }
  parent.append(element('small','availability is checked on the target before work. GC and sampled live allocation events remain enabled.'));
  const history = element('div');
  const id = control(parent,'previous Node memory recording',null,() => {
    history.replaceChildren();
    load.disabled = !id.value.trim();
  });
  const load = button('list observed heap fields',async () => {
    const recording = id.value.trim();
    load.disabled = true;
    try {
      const host = await discover({source:'node.memory',node_heap_recording:recording});
      if (!id.isConnected || recording !== id.value.trim()) return;
      const observed = host.sources[0].heap_fields.observed;
      const {node,v8,fields:available} = observed.inventory;
      history.replaceChildren(element('small',node + ' · V8 ' + v8 + ' · ' + observed.scope),
        element('small','program SHA-256 · ' + observed.program.sha256));
      const add = control(history,'add an observed field',null,name => {
        if (name && !names().includes(name)) {
          fields.value = [...names(),name].join('\n');
          update();
        }
        add.value = '';
      },'select');
      add.append(new Option('choose a field',''));
      for (const {name,unit,window} of available) add.append(new Option(name + ' · ' + unit + ' · ' + window,name));
    } catch (error) {
      if (recording === id.value.trim()) history.textContent = error.message;
    } finally {
      load.disabled = !id.value.trim();
    }
  });
  load.disabled = true;
  parent.append(load,history);
}

export function settings(parent,inventory,selected,plan,change,schema,catalog,discover) {
  parent.replaceChildren();
  if (selected.has('node.memory')) nodeHeap(parent,plan,change,schema.node_heap_fields,discover);
  if (selected.has('chromium.page')) chromium(parent,plan,change,schema);
  if (['chromium.page','node.cpu','deno.cpu','bun.cpu'].some(id => selected.has(id))) {
    scripts(parent,plan,change);
  }
  if (selected.has('bun.cpu')) {
    const modules = control(parent,'Bun modules to instrument · one input path per line',
      plan.bun_scripts?.join('\n'),value => {
        const paths = value.split('\n').filter(Boolean);
        const max = schema.bun_scripts.maxItems;
        modules.setCustomValidity(paths.length > max ? 'choose up to ' + max + ' modules' :
          new Set(paths).size !== paths.length ? 'duplicate module' : '');
        change('bun_scripts',paths.length ? paths : undefined);
      },'textarea');
    modules.rows = 2;
    parent.append(element('small','optional. list exact JavaScript or TypeScript recording inputs. a Bun preload appends an identity probe to these modules in memory and retains their source. timing and behavior can change.','warning'));
  }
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
  const profiles = inventory.host.profile_sources;
  if (selected.has('windows.etw')) etw(parent,profiles,plan,change,schema);
  if (inventory.host.os === 'linux' && profiles?.events?.length && (selected.has('hardware') || selected.has('linux.perf'))) {
    linuxCounters(parent,profiles,plan,change,selected);
  }
  if (inventory.host.os === 'macos' && selected.has('hardware') && profiles) {
    const details = element('details');
    details.append(element('summary','CPU core types and native counter definitions'),element('pre',json(profiles,true)));
    parent.append(details,element('small','process accounting exposes fixed fields. use Instruments for sampled CPU counters.'));
  }
  if (selected.has('cuda.events') && selected.has('metal.compute')) {
    parent.append(element('small','choose one GPU profiler per prepared launch.','warning'));
  } else if (selected.has('cuda.events') || selected.has('metal.compute')) {
    gpuSettings(parent,plan,change,selected.has('metal.compute'),inventory.gpu);
  }
}
