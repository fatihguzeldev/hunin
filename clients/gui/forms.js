import {button,element,json,parse} from './charts.js';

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

function planFields(fields,plan,update,discover) {
  const mode = labelled(fields,'target mode', element('select'));
  for (const value of ['launch','prepared','attach']) mode.append(new Option(value,value));
  mode.value = plan.mode ?? (plan.pid != null ? 'attach' : 'launch');
  const target = element('div');
  const inventory = element('div');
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
    } else {
      const argv = labelled(target,'executable and arguments · one per line',element('textarea'));
      argv.rows = 3;
      argv.value = (plan.argv ?? []).join('\n');
      argv.required = true;
      argv.oninput = () => change('argv',argv.value.split('\n'));
      field(target,'working directory',plan.cwd,value => change('cwd',value || undefined));
    }
  }
  showTarget();
  mode.onchange = () => {
    change('mode',mode.value);
    if (mode.value === 'attach') {
      change('argv',undefined);
      change('cwd',undefined);
    } else change('pid',undefined);
    showTarget();
  };
  const cadence = field(fields,'sampling interval in ms',plan.interval_ms,value => {
    cadence.setCustomValidity('');
    change('interval_ms',value ? whole(cadence,value) : undefined);
  });
  const choose = button('choose sources on this machine',async () => {
    choose.disabled = true;
    try {
      const {sources} = await discover();
      inventory.replaceChildren(element('p','the default applies until you choose a source. preview checks the selected combination.'));
      for (const source of sources) {
        const existing = (plan.sources ?? []).find(s => (s.id ?? s) === source.id);
        const select = element('select');
        select.setAttribute('aria-label',source.id);
        for (const role of ['off','required','optional']) select.append(new Option(role,role));
        select.value = existing ? (existing.optional ? 'optional' : 'required') : 'off';
        select.onchange = () => {
          const next = (plan.sources ?? []).filter(s => (s.id ?? s) !== source.id);
          if (select.value === 'required') next.push(source.id);
          if (select.value === 'optional') next.push({id:source.id,optional:true});
          change('sources',next);
        };
        const line = element('div',null,'tools');
        line.append(select,element('strong',source.id),element('span',source.modes.join(', ')));
        inventory.append(line,element('small',source.scope + ' · ' + source.delivery));
      }
    } catch (error) {
      inventory.replaceChildren(element('p',error.message,'warning'));
      choose.disabled = false;
    }
  });
  fields.insertBefore(target,cadence.parentElement);
  fields.append(choose,inventory);
}

export function editorFields(name,input,latest,discover) {
  const fields = document.getElementById('fields');
  const args = document.getElementById('arguments');
  fields.replaceChildren();
  const keys = {
    investigate:['title','notes'],save:['title'],import:['path','format','title'],inspect:['path','format'],
    status:['search'],request:['request'],sdk:['language'],get:['id'],export:['id','path'],wait:['id']
  }[name] ?? [];
  function update(key,value) {
    const data = parse(args.value);
    data[key] = value;
    args.value = json(data,true);
  }
  for (const key of keys) field(fields,key,input[key],value => update(key,value));
  if (name === 'preview') planFields(fields,input.plan,update,discover);
  if (name === 'control' && input.action === 'save') {
    for (const key of ['start_ns','end_ns']) {
      const box = field(fields,key,input[key],value => update(key,whole(box,value)));
      box.required = true;
      box.inputMode = 'numeric';
    }
    fields.append(element('p','the end is exclusive. collection continues while you choose the interval.'));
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
      label.append(box, ' ' + (item.title ?? item.plan?.argv?.[0] ?? item.kind) + ' · ' + item.id.slice(0,10));
      choices.append(label);
    }
    fields.append(choices);
  }
  document.getElementById('key').textContent = input.request ? 'request ' + input.request : '';
}
