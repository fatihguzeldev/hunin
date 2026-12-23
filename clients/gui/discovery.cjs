// Each test opens an isolated headless page and exercises passive GUI operations.
const { project, gui } = require('./session.cjs');
const assert = require('node:assert/strict');
const { existsSync, writeFileSync } = require('node:fs');
const { join } = require('node:path');
const test = require('node:test');

async function workspace(t) {
  const {dir,start,cli,cleanup} = project();
  const {page,close} = await gui(start);
  t.after(async () => { await close(); cleanup(); });
  const requests = [];
  page.on('request',request => {
    if (request.url().endsWith('/api')) requests.push(request.postDataJSON());
  });
  await page.getByRole('button',{name:'discover capabilities'}).waitFor();
  await page.uncheck('#monitor');
  const draft = async () => JSON.parse(await page.inputValue('#arguments'));
  const choose = () => page.getByRole('button',{name:'choose sources on this machine'}).click();
  return {dir,page,cli,draft,choose,requests};
}

test('filter host candidates and open a draft without probing or recording',async t => {
  const {page,cli,draft,requests} = await workspace(t);
  const before = cli('status').revision;
  await page.getByRole('button',{name:'discover capabilities'}).click();
  await page.locator('.host-summary').waitFor();
  await page.getByRole('button',{name:'host inventory'}).click();
  const host = JSON.parse(await page.textContent('#evidence'));
  assert.equal(host.os,cli('discover').host.os);
  assert.match(await page.textContent('.host-summary'),new RegExp(host.architecture));
  const bar = page.locator('#summary');
  const filter = name => bar.getByRole('combobox',{name,exact:true});
  await filter('runtime').selectOption('python');
  await filter('observation').selectOption('allocation');
  await filter('start mode').selectOption('attach');
  await bar.getByText('apply filters').click();
  const item = page.locator('#results article').filter({hasText:'python.memory'});
  await item.getByText('different start mode required').waitFor();
  assert.equal(await item.locator('button').count(),0);
  assert.match(await item.textContent(),/prepared/);
  const discover = requests.filter(r => r.operation === 'discover').at(-1);
  assert.equal(discover.input.runtime,'python');
  assert.equal(discover.input.observation,'allocation');
  assert.equal(discover.input.mode,'attach');
  await filter('start mode').selectOption('prepared');
  await bar.getByText('apply filters').click();
  await item.getByRole('button',{name:'plan with python.memory'}).waitFor();
  await item.locator('summary').click();
  await item.getByText(/tracemalloc/).first().waitFor();
  await item.getByText(/traced_live \(bytes\)/).waitFor();
  await item.getByRole('button',{name:'plan with python.memory'}).click();
  assert.deepEqual((await draft()).plan,{mode:'prepared',argv:[],sources:['python.memory']});
  const rolling = page.getByLabel('rolling history',{exact:true});
  await rolling.check();
  const rows = page.getByLabel('maximum rows',{exact:true});
  await rows.fill('0');
  assert.equal(await rows.evaluate(input => input.validity.valid),false);
  await rows.fill('187');
  assert.deepEqual((await draft()).plan.rolling,{max_rows:187});
  const bytes = page.getByLabel('maximum bytes',{exact:true});
  await bytes.fill('1');
  assert.equal(await bytes.evaluate(input => input.validity.valid),false);
  assert.deepEqual((await draft()).plan.rolling,{max_rows:187});
  await bytes.fill('4096');
  assert.equal(await bytes.evaluate(input => input.validity.valid),true);
  assert.deepEqual((await draft()).plan.rolling,{max_rows:187,max_bytes:4096});
  await rolling.uncheck();
  assert.equal('rolling' in (await draft()).plan,false);
  assert.equal(cli('status').revision,before);
  assert.ok(requests.every(r => ['status','catalog','discover'].includes(r.operation)));
});

test('source filters keep manual choices and a canceled edit cannot change reviewed work',async t => {
  const {dir,page,draft,choose,requests} = await workspace(t);
  const marker = join(dir,'must-not-run');
  const plan = {
    mode:'prepared',interval_ms:71,sources:['process',{id:'threads',optional:true}],
    argv:[process.execPath,'-e',"require('node:fs').writeFileSync(" + JSON.stringify(marker) + ",'ran')"]
  };
  await page.getByRole('button',{name:'plan a recording'}).click();
  await page.locator('#structured summary').click();
  await page.fill('#arguments',JSON.stringify({plan}));
  await choose();
  const form = page.locator('#fields');
  await form.getByLabel('observation').selectOption('custom');
  await form.getByLabel('sdk',{exact:true}).selectOption('optional');
  const wanted = {...plan,sources:[...plan.sources,{id:'sdk',optional:true}]};
  assert.deepEqual((await draft()).plan,wanted);
  await form.getByLabel('observation').selectOption('cpu_time');
  await form.getByLabel('process',{exact:true}).waitFor();
  assert.equal(await form.getByLabel('process',{exact:true}).inputValue(),'required');
  assert.equal(await form.getByLabel('sdk',{exact:true}).count(),0);
  assert.deepEqual((await draft()).plan,wanted);
  await page.click('#submit');
  await page.getByRole('button',{name:'edit plan'}).click();
  await choose();
  await form.getByRole('button',{name:'remove sdk'}).click();
  assert.deepEqual((await draft()).plan,plan);
  await page.click('#close');
  await page.getByRole('button',{name:'review recording'}).click();
  assert.deepEqual((await draft()).plan,wanted);
  assert.equal(await page.textContent('#submit'),'confirm record');
  assert.equal(existsSync(marker),false);
  assert.ok(requests.some(r => r.operation === 'preview'));
  assert.ok(!requests.some(r => r.operation === 'record'));
});

test('live changes and hardware settings use inventory, including blocked removals',async t => {
  const {page,draft,choose} = await workspace(t);
  // Simulate a Linux host with a cgroup mount that disappeared after admission.
  await page.route('**/api',async route => {
    if (route.request().postDataJSON().operation !== 'discover') return route.continue();
    const response = await route.fetch();
    const data = await response.json();
    data.host = {...data.host,os:'linux',profile_sources:{events:[{name:'cycles'},{name:'dtlb_write_misses'}]}};
    const hardware = data.sources.find(s => s.id === 'hardware');
    data.sources = [hardware,{...hardware,id:'linux.io',live_change:true}];
    data.alternatives = [{...hardware,id:'linux.cgroup',live_change:true,reason:'mount unavailable'}];
    await route.fulfill({response,json:data});
  });
  await page.getByRole('button',{name:'plan a recording'}).click();
  await choose();
  await page.getByLabel('hardware',{exact:true}).selectOption('optional');
  const box = page.getByLabel('dtlb_write_misses',{exact:true});
  await box.check();
  assert.deepEqual((await draft()).plan.linux_events,['dtlb_write_misses']);
  await box.uncheck();
  assert.equal((await draft()).plan.linux_events,undefined);
  await box.check();
  await page.getByLabel('hardware',{exact:true}).selectOption('off');
  assert.equal((await draft()).plan.linux_events,undefined);
  await page.selectOption('#operation','control');
  for (const action of ['add_source','remove_source']) {
    await page.fill('#arguments',JSON.stringify({request:'draft',id:'draft',action}));
    const select = page.locator('#fields').getByRole('combobox',{name:'source',exact:true});
    await select.selectOption('linux.io');
    assert.equal((await draft()).source,'linux.io');
    const options = await select.locator('option').allTextContents();
    assert.equal(options.includes('linux.cgroup'),action === 'remove_source');
    assert.ok(!options.includes('threads'));
  }
});

test('instruments settings preview effects without starting an observer',async t => {
  const {page,cli,draft,choose,requests} = await workspace(t);
  const inventory = cli('discover');
  const source = inventory.sources.find(s => s.id === 'macos.instruments');
  if (!source) return t.skip('requires an inventory with Instruments');
  await page.getByRole('button',{name:'plan a recording'}).click();
  await page.getByLabel('target mode').selectOption('attach');
  await page.getByLabel('existing process id').fill(String(process.pid));
  await choose();
  await page.getByLabel('macos.instruments',{exact:true}).selectOption('required');
  const mode = page.getByLabel('Instruments mode');
  assert.deepEqual(await mode.locator('option').allTextContents(),source.choices.instruments);
  await mode.selectOption('system');
  assert.equal((await draft()).plan.instruments,'system');
  await page.getByLabel(/additional Instruments tables/).fill('virtual-memory\nthread-state');
  assert.deepEqual((await draft()).plan.instruments_tables,['virtual-memory','thread-state']);
  await page.click('#submit');
  await page.getByRole('button',{name:'review recording'}).waitFor();
  const preview = JSON.parse(await page.textContent('#raw'));
  assert.equal(preview.effects.launches,0);
  assert.equal(preview.effects.instruments.shared_activity,true);
  assert.equal(preview.effects.instruments.mode,'system');
  assert.deepEqual(preview.effects.instruments.tables,['virtual-memory','thread-state']);
  assert.equal(cli('status').recordings.length,0);
  assert.ok(!requests.some(r => r.operation === 'record'));
});

test('Bun instrumentation is optional and scoped to selected inputs',async t => {
  const {page,draft,choose,requests} = await workspace(t);
  await page.getByRole('button',{name:'plan a recording'}).click();
  await page.getByLabel('target mode').selectOption('prepared');
  await choose();
  const source = page.getByLabel('bun.cpu',{exact:true});
  await source.selectOption('required');
  await page.getByLabel(/recording inputs/).fill('library.mjs\nmain.ts');
  assert.equal((await draft()).plan.bun_scripts,undefined);
  await page.getByLabel(/Bun modules to instrument/).fill('main.ts');
  assert.deepEqual((await draft()).plan.bun_scripts,['main.ts']);
  await source.selectOption('off');
  assert.deepEqual((await draft()).plan.inputs,['library.mjs','main.ts']);
  assert.equal((await draft()).plan.bun_scripts,undefined);
  assert.ok(!requests.some(r => ['preview','record'].includes(r.operation)));
});

test('Chromium attachment needs explicit IDs and a matching process',async t => {
  const {dir,page,draft,choose,requests} = await workspace(t);
  await page.getByRole('button',{name:'plan a recording'}).click();
  await page.getByLabel('target mode').selectOption('attach');
  // A valid-looking selection for a non-browser process must never arm.
  await page.getByLabel('existing process id').fill(String(process.pid));
  await choose();
  await page.getByLabel('chromium.page',{exact:true}).selectOption('required');
  const target = 'A'.repeat(32);
  const loader = '1'.repeat(32);
  await page.getByLabel('page target ID').fill(target);
  await page.getByLabel('DevTools port').fill('9222');
  await page.getByLabel('recording duration in ms').fill('2000');
  const script = join(dir,'local.js');
  writeFileSync(script,'const declared = true;');
  await page.getByLabel(/recording inputs/).fill(script);
  await page.getByLabel('document loader ID').fill('../invalid');
  await page.click('#submit');
  assert.equal(requests.some(r => r.operation === 'preview'),false);
  await page.getByLabel('document loader ID').fill(loader);
  const selected = {target,loader,port:9222};
  assert.deepEqual((await draft()).plan.browser_context,selected);
  const scope = page.getByRole('combobox',{name:'profile context'});
  const frame = 'B'.repeat(32), frame_loader = '2'.repeat(32), worker = 'C'.repeat(32);
  await scope.selectOption('frame');
  await page.getByLabel('nested frame ID').fill(frame);
  await page.click('#submit');
  assert.equal(requests.some(r => r.operation === 'preview'),false);
  await page.getByLabel('frame loader ID').fill(frame_loader);
  assert.deepEqual((await draft()).plan.browser_context,{...selected,frame,frame_loader});
  await scope.selectOption('worker');
  await page.getByLabel('dedicated worker target ID').fill(worker);
  assert.deepEqual((await draft()).plan.browser_context,{...selected,worker});
  await scope.selectOption('follow');
  selected.follow_workers = true;
  assert.deepEqual((await draft()).plan.browser_context,selected);
  await page.click('#submit');
  await page.getByRole('button',{name:'edit plan'}).waitFor();
  const preview = JSON.parse(await page.textContent('#raw'));
  assert.equal(preview.admissible,false);
  assert.deepEqual(preview.effects.browser_context.selection,selected);
  assert.match(preview.effects.browser_context.worker_effect,/dedicated workers/);
  assert.equal(preview.effects.browser_context.scripts.length,1);
  assert.equal(preview.effects.launches,0);
  assert.equal(await page.getByRole('button',{name:'review recording'}).count(),0);
  await page.getByRole('button',{name:'edit plan'}).click();
  await choose();
  await page.getByRole('button',{name:'remove chromium.page'}).click();
  assert.equal((await draft()).plan.browser_context,undefined);
  assert.equal((await draft()).plan.duration_ms,2000);
  assert.deepEqual((await draft()).plan.inputs,[script]);
  assert.ok(!requests.some(r => r.operation === 'record'));
});

test('historical Node heap fields require an explicit selection in the draft',async t => {
  const {page,draft,choose,requests} = await workspace(t);
  await page.route('**/api',async route => {
    const {operation,input} = route.request().postDataJSON();
    if (operation !== 'discover' || !input.node_heap_recording) return route.continue();
    assert.equal(input.source,'node.memory');
    assert.equal(input.node_heap_recording,'older');
    assert.ok(input.project);
    const inventory = {node:'v25.9.0',v8:'14',fields:[
      {name:'total_allocated_bytes',unit:'bytes',window:'since isolate creation'}]};
    const observed = {inventory,scope:'historical only',program:{sha256:'a'.repeat(64)}};
    await route.fulfill({json:{sources:[{heap_fields:{observed}}]}});
  });
  await page.getByRole('button',{name:'plan a recording'}).click();
  await page.getByLabel('target mode').selectOption('prepared');
  await choose();
  await page.getByLabel('node.memory',{exact:true}).selectOption('required');
  await page.getByLabel('previous Node memory recording').fill('older');
  await page.getByRole('button',{name:'list observed heap fields'}).click();
  const add = page.getByLabel('add an observed field');
  await add.waitFor();
  assert.match(await page.locator('.source-settings').innerText(),/historical only/);
  assert.equal((await draft()).plan.node_heap_fields,undefined);
  await add.selectOption('total_allocated_bytes');
  assert.deepEqual((await draft()).plan.node_heap_fields,['total_allocated_bytes']);
  const names = page.getByLabel('one V8 heap field per line');
  await names.fill('size\nsize');
  assert.equal(await names.evaluate(e => e.checkValidity()),false);
  await page.getByRole('button',{name:'remove node.memory'}).click();
  assert.equal((await draft()).plan.node_heap_fields,undefined);
  assert.ok(!requests.some(r => r.operation === 'record'));
});

test('JFR event controls retain nanoseconds and show converter effects before dispatch',async t => {
  const {dir,page,draft,choose,requests} = await workspace(t);
  // Only a plan is reviewed. Both paths are local sentinels with no dependency on a JDK.
  const java = join(dir,process.platform === 'win32' ? 'java.exe' : 'java');
  const tool = join(dir,'jfr');
  writeFileSync(java,'fixture',{mode:0o700});
  writeFileSync(tool,'fixture',{mode:0o700});
  await page.getByRole('button',{name:'plan a recording'}).click();
  await page.getByLabel('target mode').selectOption('prepared');
  await page.getByLabel(/executable and arguments/).fill(java);
  await choose();
  await page.getByLabel('hotspot.jfr',{exact:true}).selectOption('required');
  await page.getByLabel('JFR converter path').fill(tool);
  await page.getByLabel('retain native field definitions').selectOption('yes');
  const form = page.locator('.source-settings');
  assert.ok((await form.locator('datalist option').evaluateAll(options => options.map(item => item.value))).includes('jdk.FileRead'));
  await form.getByRole('button',{name:'add event'}).click();
  await form.getByLabel('event name').fill('jdk.FileRead');
  await form.getByLabel('threshold in ns').fill('0');
  await form.getByLabel('period in ns').fill('1');
  await page.click('#submit');
  assert.equal(requests.some(r => r.operation === 'preview'),false);
  await form.getByLabel('period in ns').fill('');
  await form.getByLabel('stack trace').selectOption('off');
  await form.getByRole('button',{name:'add event'}).click();
  await form.getByLabel('event name').last().fill('custom.Timer');
  const exact = '9007199254740993';
  await form.getByLabel('period in ns').last().fill(exact);
  assert.match(await page.inputValue('#arguments'),new RegExp(exact));
  await form.getByLabel('events to export').selectOption('recorded');
  assert.equal((await draft()).plan.jfr_events,'recorded');
  assert.equal((await draft()).plan.jfr_metadata,true);
  assert.equal(await form.getByLabel('event name').count(),0);
  await form.getByLabel('events to export').selectOption('selected');
  assert.deepEqual((await draft()).plan.jfr_events[0],{name:'jdk.FileRead',threshold_ns:0,stackTrace:false});
  await page.click('#submit');
  await page.getByRole('button',{name:'review recording'}).waitFor();
  const result = JSON.parse(await page.textContent('#raw'));
  const converter = result.sources[0].conversion;
  assert.equal(converter.format,'jfr-json');
  assert.deepEqual(converter.metadata.args,['metadata','input.jfr']);
  assert.ok((await page.textContent('#summary')).includes(converter.effect));
  assert.ok((await page.textContent('#summary')).includes('custom.Timer#period=' + exact + 'ns'));
  assert.match(converter.startup_settings,/jdk.FileRead#threshold=0ns,jdk.FileRead#stackTrace=false/);
  assert.ok(converter.startup_settings.includes('custom.Timer#period=' + exact + 'ns'));
  assert.ok(!requests.some(r => r.operation === 'record'));
});

test('EventPipe provider settings can be edited without retaining a removed converter',async t => {
  const {page,draft,choose} = await workspace(t);
  await page.getByRole('button',{name:'plan a recording'}).click();
  await page.getByLabel('target mode').selectOption('prepared');
  await choose();
  await page.getByLabel('coreclr.eventpipe',{exact:true}).selectOption('required');
  const form = page.locator('.source-settings');
  await form.getByLabel('EventPipe converter path').fill('tools/TraceExport');
  await form.getByRole('button',{name:'add provider'}).click();
  await form.getByLabel('provider name').fill('MyProvider');
  await form.getByLabel('keywords').fill('0x400');
  await form.getByLabel('level').fill('3');
  assert.deepEqual((await draft()).plan.eventpipe_providers,[{name:'MyProvider',keywords:'0x400',level:3}]);
  await page.getByRole('button',{name:'remove coreclr.eventpipe'}).click();
  const cleared = (await draft()).plan;
  assert.equal(cleared.eventpipe_providers,undefined);
  assert.equal(cleared.eventpipe_tool,undefined);
});

test('counter controls preserve PMU group, overflow sampling and explicit GPU replay bounds',async t => {
  const {page,draft,choose,requests} = await workspace(t);
  await page.route('**/api',async route => {
    if (route.request().postDataJSON().operation !== 'discover') return route.continue();
    const response = await route.fetch();
    const data = await response.json();
    const profile_sources = {events:[{name:'cycles'},{name:'instructions'}],
      software_events:[{name:'sw_page_faults_min'},{name:'sw_cpu_migrations'}],
      pmus:{devices:{cpu_core:{selectable:true,events:{retired:'event=0xc0'}}}}};
    data.host = {...data.host,os:'linux',profile_sources};
    const hardware = data.sources.find(s => s.id === 'hardware');
    data.sources = ['hardware','linux.perf','cuda.events','metal.compute'].map(id => ({...hardware,id}));
    data.gpu = {metal:{devices:[
      {device:'test device',registry_id:23,stage_sampling:true,available_counter_sets:[
        {name:'timestamp',counters:['GPUTimestamp']},{name:'statistic',counters:['VertexInvocations']}]},
      {device:'draw only',registry_id:21,stage_sampling:false,available_counter_sets:[
        {name:'other',counters:['Count']}]}
    ]}};
    data.alternatives = [];
    await route.fulfill({response,json:data});
  });
  await page.getByRole('button',{name:'plan a recording'}).click();
  await page.getByLabel('target mode').selectOption('prepared');
  await choose();
  const setting = name => page.locator('#fields').getByLabel(name,{exact:!['CPU PMU','privilege filter','precise_ip'].includes(name)});
  await setting('hardware').selectOption('optional');
  const slots = setting('launch instrumentation limit');
  await slots.fill('2');
  assert.equal((await draft()).plan.max_instrumentation,2);
  await setting('cycles').check();
  await setting('counter group').fill('pair');
  await setting('CPU PMU').selectOption('cpu_core');
  await setting('privilege filter').selectOption('user_kernel');
  await setting('logical CPU filter').fill('0');
  await page.getByRole('button',{name:'add native counter'}).click();
  await setting('event name').last().fill('retired');
  await setting('CPU PMU').last().selectOption('cpu_core');
  await setting('counter group').last().fill('pair');
  await setting('privilege filter').last().selectOption('user_kernel');
  await setting('logical CPU filter').last().fill('0');
  await setting('PMU fields').last().fill('umask=0x10');
  assert.deepEqual((await draft()).plan.linux_events,[
    {name:'cycles',group:'pair',pmu:'cpu_core',cpu:0,privilege_filter:'user_kernel'},
    {name:'retired',group:'pair',pmu:'cpu_core',cpu:0,privilege_filter:'user_kernel',terms:{umask:16}}
  ]);
  await setting('linux.perf').selectOption('optional');
  await setting('sample a selected perf event').check();
  await setting('sampling period').fill('25000');
  await setting('precise_ip').selectOption('2');
  assert.deepEqual((await draft()).plan.linux_sample,{event:'cycles',period:25000,precise_ip:2});
  await setting('sw_cpu_migrations').check();
  await setting('privilege filter').last().selectOption('kernel');
  assert.deepEqual((await draft()).plan.linux_events[2],{name:'sw_cpu_migrations',privilege_filter:'kernel'});
  await setting('sw_cpu_migrations').uncheck();
  await setting('event name').last().fill('sw_page_faults_min');
  await setting('sampling period').fill('16');
  await setting('precise_ip').selectOption('0');
  assert.deepEqual((await draft()).plan.linux_sample,{event:{name:'sw_page_faults_min'},period:16,precise_ip:0});
  await setting('linux.perf').selectOption('off');
  assert.equal((await draft()).plan.linux_sample,undefined);
  assert.equal((await draft()).plan.linux_events.length,2);
  await setting('cuda.events').selectOption('required');
  const passes = setting('one CUDA group per line');
  await passes.fill('sm__cycles_active.sum, dram__bytes.sum\nl1tex__t_bytes.sum');
  assert.equal((await draft()).plan.gpu.allow_replay,false);
  assert.equal(await passes.evaluate(e => e.checkValidity()),false);
  await setting('authorize GPU replay within this limit').check();
  assert.equal(await passes.evaluate(e => e.checkValidity()),false);
  await setting('maximum GPU passes').fill('2');
  assert.equal(await passes.evaluate(e => e.checkValidity()),true);
  assert.deepEqual((await draft()).plan.gpu,{allow_replay:true,max_passes:2,
    passes:[['sm__cycles_active.sum','dram__bytes.sum'],['l1tex__t_bytes.sum']]});
  await setting('cuda.events').selectOption('off');
  assert.equal((await draft()).plan.gpu,undefined);
  await setting('metal.compute').selectOption('required');
  const add = page.locator('#fields').getByLabel('append a Metal pass');
  assert.deepEqual(await add.locator('option').allTextContents(),['choose a set','timestamp','statistic']);
  assert.match(await page.locator('#fields').innerText(),/test device · registry 23 · timestamp \(GPUTimestamp\)/);
  await add.selectOption('statistic');
  assert.deepEqual((await draft()).plan.gpu,{allow_replay:false,max_passes:1,passes:[['statistic']]});
  await add.selectOption('timestamp');
  assert.equal(await setting('one Metal set per line').evaluate(e => e.checkValidity()),false);
  assert.deepEqual((await draft()).plan.gpu.passes,[['statistic'],['timestamp']]);
  assert.equal((await draft()).plan.max_instrumentation,2);
  await slots.fill('0');
  assert.equal((await draft()).plan.max_instrumentation,0);
  await slots.fill('');
  assert.equal((await draft()).plan.max_instrumentation,undefined);
  assert.ok(!requests.some(r => r.operation === 'record'));
});

test('ETW counter controls require system-wide consent and an ordered distinct group',async t => {
  const {page,draft,choose,requests} = await workspace(t);
  await page.route('**/api',async route => {
    if (route.request().postDataJSON().operation !== 'discover') return route.continue();
    const response = await route.fetch();
    const data = await response.json();
    data.host = {...data.host,os:'windows',profile_sources:{max_simultaneous_sources:2,
      sources:[{source:3,description:'test event'},{source:7,description:'test counter'}]}};
    data.sources = [{...data.sources.find(s => s.id === 'hardware'),id:'windows.etw'}];
    data.alternatives = [];
    await route.fulfill({response,json:data});
  });
  await page.getByRole('button',{name:'plan a recording'}).click();
  await page.getByLabel('target mode').selectOption('launch');
  await choose();
  const setting = name => page.locator('#fields').getByLabel(name,{exact:true});
  await setting('windows.etw').selectOption('required');
  const scope = setting('allow system-wide ETW recording');
  const counters = setting('processor counter source numbers');
  assert.equal(await scope.evaluate(e => e.checkValidity()),false);
  assert.equal(await counters.isDisabled(),true);
  await scope.check();
  await setting('include system file, disk and network activity').check();
  for (const text of ['7,7','3,7,9','-1','4294967296']) {
    await counters.fill(text);
    assert.equal(await counters.evaluate(e => e.checkValidity()),false);
    assert.equal((await draft()).plan.etw_pmcs,undefined);
  }
  await counters.fill('7, 3');
  assert.deepEqual((await draft()).plan.etw_pmcs,[7,3]);
  assert.equal((await draft()).plan.etw_scope,'system');
  assert.equal((await draft()).plan.etw_io,true);
  await scope.uncheck();
  const plan = (await draft()).plan;
  assert.equal(plan.etw_scope,undefined);
  assert.equal(plan.etw_pmcs,undefined);
  assert.equal(plan.etw_io,undefined);
  assert.ok(!requests.some(r => r.operation === 'record'));
});

test('select a running process and pin its lifetime before attachment',async t => {
  const {page,cli,draft,requests} = await workspace(t);
  const before = cli('status').revision;
  await page.getByRole('button',{name:'discover capabilities'}).click();
  const bar = page.locator('#summary');
  await bar.getByLabel('running process').selectOption(String(process.pid));
  assert.equal(await bar.getByLabel('start mode').inputValue(),'attach');
  await bar.getByText('apply filters').click();
  await bar.getByText(/executable mappings/).waitFor();
  const input = requests.filter(r => r.operation === 'discover').at(-1).input;
  assert.equal(input.pid,process.pid);
  assert.ok(input.lifetime);
  await page.getByRole('button',{name:'plan with process',exact:true}).click();
  assert.deepEqual((await draft()).plan,{pid:process.pid,lifetime:input.lifetime,mode:'attach',sources:['process']});
  assert.ok(!await page.getByLabel('existing process id').isEditable());
  await page.getByLabel('target mode').selectOption('launch');
  assert.equal((await draft()).plan.lifetime,undefined);
  assert.equal(cli('status').revision,before);
  assert.ok(requests.every(r => ['status','catalog','discover'].includes(r.operation)));
});
