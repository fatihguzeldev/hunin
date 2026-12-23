import {element,json,parse} from './charts.js';
import {sourceChooser} from './discovery.js';

function labelled(parent,title,control) {
  const label = element('label',title);
  label.append(control);
  parent.append(label);
  return control;
}

function field(parent,title,value,change) {
  const box = labelled(parent,title,element('input'));
  box.value = value ?? '';
  box.oninput = () => change(box.value);
  return box;
}

function whole(box, value) {
  const valid = /^\d+$/.test(value);
  box.setCustomValidity(valid ? '' : 'enter an unsigned integer');
  return valid ? BigInt(value) : undefined;
}

function planFields(fields,plan,update,discover,schema) {
  const mode = labelled(fields,'target mode', element('select'));
  for (const value of ['launch','prepared','attach']) mode.append(new Option(value,value));
  mode.value = plan.mode ?? (plan.pid != null ? 'attach' : 'launch');
  const target = element('div');
  function change(key,value) {
    if (value === undefined) delete plan[key];
    else plan[key] = value;
    update('plan',plan);
  }
  function showTarget() {
    target.replaceChildren();
    if (mode.value === 'attach') {
      const pid = field(target,'existing process id',plan.pid,value => change('pid',whole(pid,value)));
      pid.required = true;
      pid.inputMode = 'numeric';
      if (plan.lifetime != null) {
        pid.readOnly = true;
        target.append(element('small','selected lifetime · ' + plan.lifetime + ' · discover again to select another process'));
      }
    } else {
      const argv = labelled(target,'executable and arguments · one per line',element('textarea'));
      argv.rows = 3;
      argv.value = (plan.argv ?? []).join('\n');
      argv.required = true;
      argv.oninput = () => change('argv',argv.value.split('\n'));
      field(target,'working directory',plan.cwd,value => change('cwd',value || undefined));
      const limit = field(target,'launch instrumentation limit',plan.max_instrumentation,value => {
        limit.setCustomValidity('');
        change('max_instrumentation',value ? whole(limit,value) : undefined);
      });
      limit.inputMode = 'numeric';
      limit.placeholder = 'optional · one slot per instrumented source';
      target.append(element('small','counts sources that instrument the launched program. required sources come first, then optional sources in plan order. no automatic replay.'));
    }
  }
  showTarget();
  mode.onchange = () => {
    change('mode',mode.value);
    if (mode.value === 'attach') {
      change('argv',undefined);
      change('cwd',undefined);
      change('max_instrumentation',undefined);
    } else {
      change('pid',undefined);
      change('lifetime',undefined);
    }
    showTarget();
  };
  const cadence = field(fields,'sampling interval in ms',plan.interval_ms,value => {
    cadence.setCustomValidity('');
    change('interval_ms',value ? whole(cadence,value) : undefined);
  });
  fields.insertBefore(target,cadence.parentElement);
  const rolling = labelled(fields,'rolling history',element('input'));
  rolling.type = 'checkbox';
  rolling.checked = plan.rolling != null;
  const limits = element('div');
  fields.append(limits);
  function configureHistory() {
    limits.replaceChildren();
    if (!rolling.checked) return;
    limits.append(element('small','monitor current values and bounds. save an interval before analysis. the oldest rows expire at either limit.'));
    for (const [key,title] of [['max_rows','maximum rows'],['max_bytes','maximum bytes']]) {
      const bound = schema.rolling.properties[key];
      const box = field(limits,title,plan.rolling[key],value => {
        const settings = {...plan.rolling};
        box.setCustomValidity('');
        if (value) {
          const amount = whole(box,value);
          if (amount == null || amount < bound.minimum || amount > bound.maximum) {
            box.setCustomValidity('enter a whole number from ' + bound.minimum + ' to ' + bound.maximum);
            return;
          }
          settings[key] = amount;
        } else delete settings[key];
        change('rolling',settings);
      });
      box.inputMode = 'numeric';
      box.placeholder = 'default ' + bound.default + ' · up to ' + bound.maximum;
    }
  }
  rolling.onchange = () => {
    change('rolling',rolling.checked ? {} : undefined);
    configureHistory();
  };
  configureHistory();
  if (discover) sourceChooser(fields,plan,mode,change,discover,schema);
}

export function editorFields(name,input,latest,discover,schema) {
  const fields = document.getElementById('fields');
  const args = document.getElementById('arguments');
  fields.replaceChildren();
  const keys = {
    investigate:['title','notes','author','reason'],knowledge:['title','notes','author','reason'],
    relevance:['purpose','target'],changes:['from'],related:['id'],save_comparison:['title'],
    save:['title'],save_reevaluation:['title'],save_inspection:['title'],import:['path','format','title'],inspect:['path','format'],
    status:['search'],request:['request'],get:['id'],query:['id'],export:['id','path'],wait:['id']
  }[name] ?? [];
  function update(key,value) {
    const data = parse(args.value);
    data[key] = value;
    args.value = json(data,true);
  }
  if (name === 'browser_contexts') {
    for (const [key,label] of [['pid','browser PID'],['lifetime','process lifetime'],['port','DevTools port'],['page','page target ID'],['loader','expected loader ID (optional)']]) {
      const rule = schema.properties[key];
      const box = field(fields,label,input[key] || '',value =>
        update(key,rule.type === 'integer' ? whole(box,value) : value || undefined));
      box.required = schema.required.includes(key);
      if (rule.pattern) {
        box.pattern = rule.pattern;
        box.placeholder = '32 uppercase hexadecimal characters';
      }
      if (rule.type === 'integer') Object.assign(box,{type:'number',min:rule.minimum,max:rule.maximum});
      box.spellcheck = false;
    }
    const workers = labelled(fields,'include dedicated workers',element('input'));
    workers.type = 'checkbox';
    workers.checked = input.workers === true;
    workers.onchange = () => update('workers',workers.checked);
    fields.append(element('small','without an expected loader, inspection reads the document currently in the selected page. addresses can appear in temporary protocol messages. only inspect a page you are authorized to access.','warning'));
  }
  if (name === 'relevance') {
    const record = ['knowledge','investigations','selections','comparisons'].flatMap(k => latest?.[k] ?? [])
      .find(r => r.id === input.id);
    if (record?.dependencies) fields.append(element('small','declared dependencies'),element('pre',json(record.dependencies,true)));
    fields.append(element('small','use locate_code, occurrence, order, transfer_cost, reuse_decision or your own purpose. enter the current facts under current in the JSON input.'));
  }
  if (name === 'reevaluate' && input.query) {
    const files = (latest?.recordings ?? []).filter(r => r.summary?.original?.interpretation === 'complete' && !r.summary.original.removed_at &&
      ['macho-debug','elf-debug','pdb'].includes(r.summary.original.format));
    if (files.length || input.query.symbols) {
      const select = labelled(fields,'retained debug file',element('select'));
      select.append(new Option('captured frames',''));
      for (const recording of files) {
        const {id,format,sha256} = recording.summary.original;
        select.append(new Option([recording.title || format,sha256.slice(0,12),recording.id].join(' · '),
          json({recording:recording.id,artifact:id})));
      }
      const symbols = input.query.symbols;
      if (symbols) {
        const existing = [...select.options].find(o => o.value &&
          parse(o.value).artifact === symbols.artifact && parse(o.value).recording === symbols.recording);
        if (!existing) select.append(new Option('previous input · ' + symbols.recording,json(symbols)));
        select.value = existing?.value ?? json(symbols);
      }
      select.onchange = () => {
        const query = parse(args.value).query;
        if (select.value) query.symbols = parse(select.value);
        else delete query.symbols;
        update('query',query);
      };
      fields.append(element('small','only matching frames change. import another debug file to make it available here.'));
    }
  }
  if (name === 'save_inspection' && input.inspection) {
    const {members,outside,size,format} = input.inspection;
    fields.append(element('p',input.path + ' · ' + format + ' · ' + members + ' inputs across all pages · ' +
      outside + ' observations outside the selection · available to readers of this recording'));
    fields.append(element('strong',input.retention === 'original' ?
      'copy the entire original (' + size + ' bytes) and every decoded observation' :
      'keep matching rows, query and provenance only. original export and reinterpretation require the external file'));
  }
  if (name === 'sdk') {
    const language = labelled(fields,'language or runtime',element('select'));
    language.append(new Option('select a bundle',''));
    for (const id of schema.properties.language.enum) language.append(new Option(id,id));
    language.value = input.language;
    language.required = true;
    language.onchange = () => update('language',language.value);
  }
  if (name === 'knowledge') {
    const category = labelled(fields,'category',element('select'));
    for (const value of ['question','hypothesis','context','requirement','method','finding','decision','answer','assessment','disagreement','correction']) {
      category.append(new Option(value,value));
    }
    category.value = input.category ?? '';
    category.required = true;
    category.onchange = () => update('category',category.value);
    if (input.id) {
      const state = labelled(fields,'state',element('select'));
      for (const value of ['current','disputed','withdrawn','corrected','resolved']) state.append(new Option(value,value));
      state.value = input.state ?? '';
      state.onchange = () => {
        update('state',state.value);
        if (state.value === 'resolved') {
          update('resolution',parse(args.value).links ?? []);
          document.getElementById('structured').open = true;
        } else update('resolution',undefined);
      };
      fields.append(element('small','record a reason for a revision. for a resolution, review the linked alternatives under resolution in the JSON input.'));
    }
  }
  for (const key of keys) {
    if (key === 'notes') {
      const area = labelled(fields,key,element('textarea'));
      area.value = input[key] ?? '';
      area.oninput = () => update(key,area.value);
    } else {
      const box = field(fields,key,input[key],value => update(key,value));
      if (key === 'reason' && name === 'knowledge' && input.id) box.required = true;
    }
  }
  if (name === 'preview') planFields(fields,input.plan,update,discover,schema.properties.plan.properties);
  if (name === 'control' && input.action === 'save') {
    for (const key of ['start_ns','end_ns']) {
      const box = field(fields,key,input[key],value => update(key,whole(box,value)));
      box.required = true;
      box.inputMode = 'numeric';
    }
    fields.append(element('p','the end is exclusive. collection continues while you choose the interval.'));
  }
  if (name === 'control' && input.action === 'pause') {
    const duration = field(fields,'pause timeout in ms',input.timeout_ms ?? 60000,
      value => update('timeout_ms',whole(duration,value)));
    duration.required = true;
  }
  if (name === 'control' && ['add_source','remove_source'].includes(input.action)) {
    const source = labelled(fields,'source',element('select'));
    source.append(new Option('select a source',''));
    if (input.source) source.append(new Option(input.source,input.source,false,true));
    source.required = true;
    source.onchange = () => update('source',source.value);
    const note = element('small','checking live source options…');
    fields.append(note);
    if (discover) discover({}).then(inventory => {
      if (!source.isConnected) return;
      const choices = input.action === 'remove_source' ?
        [...inventory.sources,...inventory.alternatives] : inventory.sources;
      for (const item of choices) {
        if (item.live_change && item.id !== input.source) source.append(new Option(item.id,item.id));
      }
      note.textContent = 'the recording checks this change when you confirm.';
    }).catch(error => { note.textContent = error.message; });
    else note.textContent = 'enter a source in the JSON input.';
  }
  if (name === 'compare_saved' && latest) {
    fields.append(element('p','add a selection or experiment to each side. for a selection with several rows, include a zero-based row index. for experiments specify a case or trial position.'));
    for (const side of ['a','b']) {
      const choose = labelled(fields,'add to side ' + side,element('select'));
      choose.append(new Option('choose a result',''));
      for (const item of [...latest.selections,...latest.experiments]) {
        choose.append(new Option((item.title ?? item.kind) + ' · ' + item.id.slice(0,10),json({[item.kind]:item.id})));
      }
      choose.onchange = () => {
        if (choose.value) update(side,[...(parse(args.value)[side] ?? []),parse(choose.value)]);
        choose.value = '';
      };
    }
  }
  if (name === 'query' && latest) {
    const choices = element('fieldset');
    choices.append(element('legend','include other recordings at the same revision'));
    const ids = new Set(input.also ?? []);
    for (const item of latest.recordings) {
      if (input.id === item.id || item.plan?.rolling) continue;
      const label = element('label');
      const box = element('input');
      box.type = 'checkbox';
      box.checked = ids.has(item.id);
      box.onchange = () => {
        if (box.checked) ids.add(item.id); else ids.delete(item.id);
        update('also',[...ids]);
      };
      label.append(box,' ' + (item.title ?? item.plan?.argv?.[0] ?? item.kind) + ' · ' + item.id.slice(0,10));
      choices.append(label);
    }
    fields.append(choices);
  }
  if (['investigate','knowledge'].includes(name) && latest) {
    const choices = element('fieldset');
    choices.append(element('legend','link project evidence'));
    const ids = new Set(input.links ?? []);
    const versions = {...input.versions};
    for (const item of [...latest.recordings,...latest.selections,...latest.experiments,...latest.comparisons,...latest.knowledge,...latest.investigations]) {
      if (input.id === item.id) continue;
      const label = element('label');
      const box = element('input');
      box.type = 'checkbox';
      box.checked = ids.has(item.id);
      box.onchange = () => {
        if (box.checked) {
          ids.add(item.id);
          versions[item.id] = item.version;
        } else {
          ids.delete(item.id);
          delete versions[item.id];
        }
        update('links',[...ids]);
        update('versions',versions);
      };
      label.append(box, ' ' + (item.title ?? item.plan?.argv?.[0] ?? item.kind) + ' · ' + item.id.slice(0,10));
      choices.append(label);
    }
    fields.append(choices);
  }
  document.getElementById('key').textContent = input.request ? 'request ' + input.request : '';
}
