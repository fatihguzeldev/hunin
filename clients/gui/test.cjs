// Run after cargo build, with playwright-core and Chromium available.
const { project, gui } = require('./session.cjs');
const assert = require('node:assert/strict');
const test = require('node:test');

test('inspect and save a pinned stack selection from a live workspace', async t => {
  const {cli,start,cleanup} = project();
  const receipt = cli('contribute',{
    request:'one',source:'independent',title:'test recording',
    rows:[
      {kind:'sample',time_ns:25,value:12,unit:'ns',stack:['main','work','work'],note:'<script>throw Error()</script>'},
      {kind:'sample',time_ns:30,value:6,unit:'ns',stack:['main','other']}
    ]
  });
  const {page,close} = await gui(start);
  t.after(async () => { await close(); cleanup(); });
  await page.locator('nav button').filter({hasText:'test recording'}).press('Enter');
  await page.locator('#revision').filter({hasText:'frozen'}).waitFor();
  await page.selectOption('#view','timeline');
  await page.click('#apply');
  await page.waitForSelector('.mark');
  assert.equal(await page.locator('.mark').count(),2);
  await page.locator('.mark').first().press('Enter');
  assert.match(await page.textContent('#evidence'),/test recording|<script>/);
  await page.selectOption('#view','paths');
  await page.click('#apply');
  await page.waitForSelector('.frame');
  assert.equal(await page.locator('.frame').count(),4);
  await page.locator('.frame').first().press('Enter');
  await page.getByRole('button',{name:'focus subtree'}).click();
  await page.getByRole('button',{name:'reset'}).click();
  for (const width of [320,768,1024,1440]) {
    await page.setViewportSize({width,height:800});
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth),true);
  }
  await page.click('#save');
  const input = JSON.parse(await page.inputValue('#arguments'));
  assert.equal(input.revision,receipt.revision);
  assert.equal(input.query.op,'paths');
  await page.getByLabel('title',{exact:true}).fill('saved in browser');
  await page.click('#submit');
  const saved = page.locator('nav button').filter({hasText:'saved in browser'});
  await saved.waitFor();
  const selection = cli('get',{id:await saved.getAttribute('data-id')});
  assert.equal(selection.result.result.total,18);
  await saved.press('Enter');
  await page.getByRole('button',{name:'reopen selection'}).click();
  await page.waitForSelector('.frame');
  assert.equal(await page.locator('.frame').count(),4);
  await page.getByRole('button',{name:'new investigation'}).click();
  await page.getByLabel('title',{exact:true}).fill('can we account for every sample?');
  await page.getByLabel('notes',{exact:true}).fill('repeated frames belong to separate paths');
  await page.getByLabel(/saved in browser/).check();
  await page.click('#submit');
  await page.locator('nav button').filter({hasText:'can we account'}).waitFor();
  const status = cli('status');
  assert.deepEqual(status.investigations[0].links,[selection.id]);
  const open = cli('contribute',{request:'open',source:'producer',close:false,title:'live',rows:[{value:3}]});
  await page.click('#refresh');
  await page.locator('nav button').filter({hasText:'live'}).click();
  await page.waitForSelector('#summary strong');
  await page.check('#follow');
  cli('contribute',{request:'close',source:'producer',id:open.id,rows:[{value:4}]});
  await page.click('#refresh');
  await page.waitForFunction(() => document.querySelectorAll('#results tbody tr').length === 2);
  assert.equal(await page.isChecked('#follow'),false);
});

const counters = [
  {name:'cycles',unit:'count',pmu:'core',cpu_filter:0,privilege_filter:'user',group:'front'},
  {name:'cycles',unit:'count',pmu:'atom',cpu_filter:3,privilege_filter:'kernel',group:'back'},
  {name:'instructions',unit:'count',pmu:null,cpu_filter:null,privilege_filter:'user',group:null}
];

test('running process drafts retain the selected lifetime without attaching',async t => {
  const {cli,start,cleanup} = project();
  const {page,close} = await gui(start);
  t.after(async () => { await close(); cleanup(); });
  const before = cli('status').revision;
  await page.getByRole('button',{name:'discover capabilities'}).click();
  await page.getByRole('button',{name:'running processes',exact:true}).click();
  const {targets} = JSON.parse(await page.textContent('#raw'));
  const index = targets.processes.findIndex(item => item.pid === process.pid);
  assert.ok(index >= 0);
  await page.locator('#results tbody tr').nth(index).getByRole('button',{name:'inspect'}).click();
  const {plan} = JSON.parse(await page.inputValue('#arguments'));
  assert.deepEqual(plan,{mode:'attach',pid:process.pid,lifetime:targets.processes[index].lifetime});
  assert.equal(await page.getByLabel('existing process id').isEditable(),false);
  await page.getByLabel('rolling history',{exact:true}).check();
  // Display a Linux counter selection on any host. No recording uses this preview.
  await page.route('**/api',async route => {
    if (route.request().postDataJSON().operation !== 'preview') return route.continue();
    const response = await route.fetch();
    const preview = await response.json();
    preview.sources.push({id:'hardware',available:true,monitoring:{
      updates:'on each poll',metrics:{instructions:'count'},counters
    }});
    await route.fulfill({response,json:preview});
  });
  await page.click('#submit');
  const summary = page.locator('#summary');
  await summary.getByText('cycles (count) · PMU core · CPU 0 · privilege user · group front',{exact:true}).waitFor();
  await summary.getByText('cycles (count) · PMU atom · CPU 3 · privilege kernel · group back',{exact:true}).waitFor();
  assert.equal(await summary.getByText(/instructions \(count\)/).count(),1);
  assert.equal(cli('status').revision,before);
});

test('a pending wait leaves rolling controls available for a borrowed process',async t => {
  const {cli,start,cleanup} = project();
  const {page,close} = await gui(start);
  let id;
  t.after(async () => {
    try {
      if (id && cli('get',{id}).status === 'active') {
        cli('control',{id,action:'stop',request:'cleanup'});
        cli('wait',{id});
      }
    } finally {
      await close();
      cleanup();
    }
  });
  const plan = {mode:'attach',pid:process.pid,interval_ms:30,duration_ms:30000,rolling:{max_rows:400}};
  await page.getByRole('button',{name:'plan a recording'}).click();
  await page.getByLabel('target mode').selectOption('attach');
  await page.getByLabel('existing process id').fill(String(plan.pid));
  await page.getByRole('button',{name:'choose sources on this machine'}).click();
  await page.getByLabel('process',{exact:true}).selectOption('required');
  await page.locator('#structured summary').click();
  const draft = JSON.parse(await page.inputValue('#arguments'));
  assert.equal(draft.plan.pid,process.pid);
  assert.deepEqual(draft.plan.sources,['process']);
  await page.fill('#arguments',JSON.stringify({plan:{...draft.plan,...plan}}));
  await page.click('#submit');
  await page.getByRole('button',{name:'review recording'}).waitFor();
  const preview = JSON.parse(await page.textContent('#raw'));
  await page.locator('#summary').getByText('rolling history · up to 400 rows or ' + preview.rolling.max_bytes + ' bytes').waitFor();
  assert.match(await page.textContent('#summary'),/save an interval before analysis/);
  assert.match(await page.textContent('#summary'),/cpu_time \(ns\).*resident_memory \(bytes\)/);
  await page.getByRole('button',{name:'review recording'}).click();
  await page.click('#submit');
  const active = page.locator('nav button').filter({hasText:/active|accepted/}).first();
  await active.waitFor();
  id = await active.getAttribute('data-id');
  await active.click();
  await page.locator('#live strong').first().waitFor();
  assert.match(await page.textContent('#live'),/missed intervals/);
  assert.match(await page.textContent('#live'),/received within polling interval|stale/);
  assert.match(await page.textContent('#live'),/observed from \d+ to \d+ ns/);
  assert.match(await page.textContent('#live'),/receipt age at update \d+ ns/);
  assert.equal(await page.getByRole('button',{name:'terminate workload'}).count(),0);
  await page.uncheck('#monitor');
  await page.locator('#live').getByText(/monitor paused/).waitFor();
  const failed = route => route.request().postDataJSON().operation === 'monitor' ?
    route.fulfill({status:503,json:{error:'monitor offline'}}) : route.continue();
  await page.route('**/api',failed);
  await page.check('#monitor');
  await page.locator('#live').getByText(/monitor update failed/).waitFor();
  assert.match(await page.textContent('#live strong:first-of-type'),/cpu_time|resident_memory/);
  const labels = await page.locator('#live > small').allTextContents();
  assert.ok(labels.some(text => text.includes('stale')));
  assert.ok(labels.every(text => !text.includes('received within polling interval')));
  await page.unroute('**/api',failed);
  // Test device and clock metadata without changing the local source set.
  const gauges = async route => {
    if (route.request().postDataJSON().operation !== 'monitor') return route.continue();
    const response = await route.fetch();
    const live = await response.json();
    live.metrics.disk = {source:'linux.disk',name:'disk_in_flight',scope:'system',target:'boot-1',
      device:'sda:8:0:unknown',continuity:'device may be reused',time_ns:12,time_bounds:[8,12],
      value:3,unit:'requests',freshness:'unknown'};
    live.metrics.memory = {source:'python.memory',name:'traced_live',scope:'python_interpreter',
      target:'one',time_ns:19,alignment_uncertainty_ns:3,value:234,unit:'bytes',freshness:'unknown'};
    for (const [i,counter] of counters.entries()) {
      live.metrics['event-'+i] = {...counter,source:'hardware',target:'one',scope:'leader_thread',
        kernel_event_id:301+i,value:10+i,running_ns:[0,71,null][i],enabled_ns:90,
        time_bounds:[12,18],time_ns:18,freshness:'stale'};
    }
    await route.fulfill({response,json:live});
  };
  await page.route('**/api',gauges);
  await page.click('#refresh');
  await page.locator('#live strong').filter({hasText:'sda:8:0:unknown'}).waitFor();
  const current = await page.locator('#live > small').allTextContents();
  assert.ok(current.some(text => text.includes('boot-1 · device may be reused · observed from 8 to 12 ns')));
  assert.ok(current.some(text => text.includes('observed at 19 ± 3 ns')));
  const event = n => page.locator('#live > strong').filter({hasText:'kernel event '+n});
  assert.equal(await event(301).textContent(),'hardware · cycles · kernel event 301 · 10 count');
  assert.equal(await event(302).textContent(),'hardware · cycles · kernel event 302 · 11 count');
  const details = n => event(n).evaluate(label => label.nextElementSibling.textContent);
  assert.equal(await details(301),'PMU core · CPU 0 · privilege user · group front · running 0 ns · enabled 90 ns');
  assert.equal(await details(302),'PMU atom · CPU 3 · privilege kernel · group back · running 71 ns · enabled 90 ns');
  assert.equal(await details(303),'no explicit PMU · no CPU filter · privilege user · independent · enabled 90 ns');
  assert.equal(await page.locator('#live .warning').count(),0);
  await page.unroute('**/api',gauges);
  await page.locator('#actions').getByRole('button',{name:'wait'}).click();
  await page.click('#submit');
  await page.locator('#waiting button').waitFor();
  await page.locator('#running').getByRole('button',{name:'save window'}).click();
  const bounds = JSON.parse(await page.inputValue('#arguments'));
  assert.equal(bounds.id,id);
  assert.ok(bounds.end_ns > bounds.start_ns);
  await page.click('#submit');
  await page.getByRole('button',{name:'end wait'}).click();
  const control = cli('request',{request:bounds.request});
  const outcome = cli('wait',{id:control.id}).outcome;
  assert.equal(outcome.status,'saved');
  assert.deepEqual(cli('get',{id:outcome.recording}).interval,[bounds.start_ns,bounds.end_ns]);
  assert.equal(cli('get',{id}).status,'active');
  await page.locator('#running').getByRole('button',{name:'stop observing'}).click();
  await page.click('#submit');
  await page.locator('#editor').waitFor({state:'hidden'});
  assert.equal(cli('wait',{id}).status,'stopped');
  assert.ok(cli('query',{id:outcome.recording}).rows.length > 0);
});

test('closing a slow export preserves recovery and frees the next control dialog',{timeout:20000},async t => {
  const {dir,cli,start,cleanup} = project();
  const {id} = cli('contribute',{request:'one',source:'app',rows:[{name:'entry'}]});
  const {page,close} = await gui(start);
  t.after(async () => { await close(); cleanup(); });
  let written,release,delivered;
  const confirmed = new Promise(resolve => { written = resolve; });
  const hold = new Promise(resolve => { release = resolve; });
  const done = new Promise(resolve => { delivered = resolve; });
  let exports = 0;
  await page.route('**/api',async route => {
    if (route.request().postDataJSON().operation !== 'export') return route.continue();
    exports++;
    const response = await route.fetch();
    written(response.ok());
    await hold;
    try { await route.fulfill({response}); } finally { delivered(); }
  });
  const input = {id,request:'delayed-export',path:require('node:path').join(dir,'copy')};
  await page.click('#operations');
  await page.selectOption('#operation','export');
  if (!await page.locator('#arguments').isVisible()) await page.click('#structured summary');
  await page.fill('#arguments',JSON.stringify(input));
  await page.click('#submit');
  try {
    assert.equal(await confirmed,true);
    await page.keyboard.press('Escape');
    assert.match(await page.textContent('#waiting'),/outcome unknown.*delayed-export/);
    await page.click('#operations');
    assert.equal(await page.locator('#operation').isEnabled(),true);
    await page.selectOption('#operation','control');
    assert.equal(await page.locator('#submit').isEnabled(),true);
  } finally {
    release();
  }
  await done;
  assert.equal(await page.inputValue('#operation'),'control');
  await page.click('#close');
  await page.getByRole('button',{name:'review submitted inputs'}).click();
  assert.deepEqual(JSON.parse(await page.inputValue('#arguments')),input);
  await page.click('#close');
  await page.getByRole('button',{name:'look up request'}).click();
  await page.locator('#title').filter({hasText:'request'}).waitFor();
  assert.equal(exports,1);
});

test('a large read cannot displace a stop sent to a borrowed target',{timeout:20000},async t => {
  const {cli,start,cleanup} = project();
  const source = cli('contribute',{request:'large',source:'app',title:'oversized reply',
    rows:[{name:'entry',note:'abc'.repeat(40000)}]});
  const {page,close} = await gui(start);
  const {id} = cli('record',{request:'borrow',plan:{
    mode:'attach',pid:process.pid,sources:['process'],duration_ms:30000
  }});
  let release;
  const hold = new Promise(resolve => { release = resolve; });
  t.after(async () => {
    release();
    if (cli('get',{id}).status === 'active') {
      cli('control',{id,action:'stop',request:'cleanup'});
      cli('wait',{id});
    }
    await close();
    cleanup();
  });
  let reading;
  const size = new Promise(resolve => { reading = resolve; });
  await page.route('**/api',async route => {
    const {operation,input} = route.request().postDataJSON();
    if (operation !== 'query' || input.id !== source.id) return route.continue();
    const response = await route.fetch();
    reading((await response.body()).length);
    await hold;
    await route.fulfill({response});
  });
  await page.click('#refresh');
  await page.locator('nav button').filter({hasText:'oversized reply'}).first().click();
  assert.ok(await size > 100000);
  await page.locator('#running').getByRole('button',{name:'stop observing'}).click();
  const control = JSON.parse(await page.inputValue('#arguments'));
  assert.equal(control.id,id);
  await page.click('#submit');
  await page.locator('#editor').waitFor({state:'hidden'});
  assert.equal(cli('wait',{id}).status,'stopped');
  const finished = page.waitForResponse(response =>
    response.request().method()==='POST' && response.request().postDataJSON().operation==='query');
  release();
  await (await finished).finished();
  assert.match(await page.textContent('#title'),/control/);
  assert.equal(process.kill(process.pid,0),true);
});

test('changing delegated access clears a paused view without restarting the server',async t => {
  const {join} = require('node:path');
  const {writeFileSync} = require('node:fs');
  const {dir,start,cleanup,cli} = project();
  const recording = cli('contribute',{request:'field',source:'test',rows:[{note:'restricted text',value:7}]});
  const grants = join(dir,'scope.json');
  const grant = fields => writeFileSync(grants,JSON.stringify({
    project:recording.project,items:{[recording.id]:{sources:{test:fields}}}
  }));
  grant(['note','value']);
  const {page,close} = await gui(op => start(op,{HUNIN_SCOPE_FILE:grants}));
  t.after(async () => { await close(); cleanup(); });
  const open = () => page.locator('nav button[data-id="' + recording.id + '"]').click();
  await open();
  await page.locator('#results').getByText('restricted text').waitFor();
  await page.uncheck('#monitor');
  const renewed = page.waitForEvent('load');
  grant(['value']);
  await renewed;
  await open();
  await page.locator('#results').getByText('7',{exact:true}).waitFor();
  assert.ok(!(await page.textContent('body')).includes('restricted text'));
  assert.equal(await page.locator('#save').isVisible(),false);
});

test('review a judgment with a contested premise and follow the publication history', async t => {
  const {cli,start,cleanup} = project();
  const premise = cli('knowledge',{request:'premise',category:'requirement',title:'interactive latency'});
  const {page,close} = await gui(start);
  t.after(async () => { await close(); cleanup(); });
  const button = name => page.getByRole('button',{name,exact:true});
  const open = title => page.locator('nav button').filter({hasText:title}).click();
  await open('interactive latency');
  await button('add linked knowledge').click();
  await page.getByRole('combobox',{name:'category',exact:true}).selectOption('decision');
  await page.getByLabel('title',{exact:true}).fill('preserve the old path');
  await page.click('#submit');
  await open('preserve the old path');
  const decision = cli('status').knowledge.find(item => item.category === 'decision');
  assert.equal(decision.versions[premise.id],premise.version);
  await open('interactive latency');
  await button('dispute').click();
  await page.getByLabel('title',{exact:true}).fill('which device?');
  await page.click('#submit');
  await open('preserve the old path');
  await page.locator('#summary .warning').filter({hasText:'which device?'}).waitFor();
  await button('changes since this version').click();
  await page.locator('#results').getByText('which device?').waitFor();
  await page.locator('#results button').first().click();
  await button('revise').click();
  await page.getByRole('combobox',{name:'state',exact:true}).selectOption('resolved');
  await page.getByLabel('reason',{exact:true}).fill('confirmed only desktop users');
  await page.click('#submit');
  await page.locator('#editor').waitFor({state:'hidden'});
  const same = cli('get',{id:decision.id});
  assert.equal(same.version,decision.version);
  assert.deepEqual(same.review.issues,[]);
  await open('interactive latency');
  await button('related work').click();
  await page.locator('#results').getByText('preserve the old path').waitFor();
});

test('pin a comparison of two previously saved selections', async t => {
  const {cli,start,cleanup} = project();
  for (const value of [10,20]) {
    const {id,revision} = cli('contribute',{request:'r'+value,source:'queue',rows:[{value,unit:'ns'}]});
    cli('save',{id,revision,request:'s'+value,title:'time '+value,query:{}});
  }
  const {page,close} = await gui(start);
  t.after(async () => { await close(); cleanup(); });
  await page.locator('nav button').filter({hasText:'time 10'}).click();
  await page.getByRole('button',{name:'compare',exact:true}).click();
  const sideB = page.getByLabel('add to side b');
  const row = sideB.locator('option').filter({hasText:'time 20'});
  await sideB.selectOption(await row.getAttribute('value'));
  await page.click('#submit');
  await page.getByRole('button',{name:'save comparison',exact:true}).click();
  const pinned = JSON.parse(await page.inputValue('#arguments')).revision;
  await page.getByLabel('title',{exact:true}).fill('both times');
  await page.click('#submit');
  await page.locator('nav button').filter({hasText:'both times'}).click();
  const item = cli('get',{id:cli('status').comparisons[0].id});
  assert.equal(item.view,pinned);
  assert.equal(item.result.inputs.length,2);
  assert.equal(item.result.inputs[0].reference.selection,cli('status',{search:'time 10'}).selections[0].id);
});

test('pause between cases and resume the original experiment from the browser',async t => {
  const {existsSync,writeFileSync,readFileSync} = require('node:fs');
  const {join} = require('node:path');
  const {setTimeout:delay} = require('node:timers/promises');
  const {cli,dir,start,cleanup} = project();
  const script = join(dir,'work.cjs');
  const gate = join(dir,'continue');
  const log = join(dir,'dispatch');
  writeFileSync(script,`const fs = require('node:fs');
fs.appendFileSync('dispatch',process.argv[2]+'\\n');
const deadline = Date.now() + 10000;
const wait = setInterval(() => {
  if (fs.existsSync('continue') || Date.now() >= deadline) clearInterval(wait);
}, 40);
`);
  const {page,close} = await gui(start);
  const cases = ['A','B'].map(name => ({name,plan:{
    argv:[process.execPath,script,name],cwd:dir,sources:['process'],preparation_ms:30000
  }}));
  const {id} = cli('experiment',{request:'experiment',method:{cases}});
  t.after(async () => {
    writeFileSync(gate,'');
    try {
      if (['paused','active','accepted'].includes(cli('get',{id}).status)) {
        cli('control',{id,request:'cleanup',action:'stop'});
        cli('wait',{id});
      }
    } finally {
      await close();
      cleanup();
    }
  });
  // Debug builds verify the Node binary before each dispatch.
  for (let i=0; i<600 && !existsSync(log); ++i) await delay(50);
  assert.equal(readFileSync(log,'utf8'),'A\n');
  await page.click('#refresh');
  await page.locator('#running').getByRole('button',{name:'pause after trial'}).click();
  await page.click('#submit');
  await page.locator('#editor').waitFor({state:'hidden'});
  writeFileSync(gate,'');
  for (let i=0; i<100 && cli('get',{id}).status !== 'paused'; ++i) await delay(30);
  const paused = cli('get',{id});
  assert.equal(paused.status,'paused');
  assert.equal(readFileSync(log,'utf8'),'A\n');
  await page.click('#refresh');
  await page.locator('#running').getByRole('button',{name:'resume experiment'}).click();
  assert.equal(JSON.parse(await page.inputValue('#arguments')).expected_version,paused.version);
  await page.click('#submit');
  await page.locator('#editor').waitFor({state:'hidden'});
  assert.equal(cli('wait',{id,timeout_ms:25000}).status,'complete');
  assert.equal(readFileSync(log,'utf8'),'A\nB\n');
});

test('read-only access limits discovery and keeps SDK guidance passive',async t => {
  const {cli,start,cleanup} = project();
  const {id,revision} = cli('contribute',{source:'timer',title:'example',request:'t',rows:[{value:7}]});
  const {page,close} = await gui(op => start(op,{HUNIN_PERMISSIONS:'read'}));
  t.after(async () => { await close(); cleanup(); });
  await page.getByRole('button',{name:'sdk guidance'}).click();
  await page.getByRole('combobox',{name:'language or runtime'}).selectOption('go');
  await page.click('#submit');
  await page.locator('#summary').getByText('build arguments').waitFor();
  const file = page.locator('#results details').filter({hasText:'copy probe.go'});
  await file.locator('summary').click();
  assert.equal(await file.locator('pre').textContent(),cli('sdk',{language:'go'}).files['probe.go']);
  const guide = cli('sdk',{language:'go'});
  await page.locator('#summary').getByText(guide.bundle_sha256).waitFor();
  await page.getByRole('button',{name:'prepare query for go.cpu'}).click();
  const read = guide.verification.find(r => r.arguments.source === 'go.cpu');
  assert.deepEqual(JSON.parse(await page.inputValue('#arguments')),read.arguments);
  await page.keyboard.press('Escape');
  await page.locator('#editor').waitFor({state:'hidden'});
  await page.locator('nav button[data-id="' + id + '"]').click();
  await page.waitForSelector('#results table');
  assert.equal(await page.locator('#save').isVisible(),false);
  assert.equal(await page.getByRole('button',{name:'export recording'}).count(),0);
  assert.equal(await page.getByRole('button',{name:'review removal'}).count(),0);
  assert.equal(await page.getByRole('button',{name:'new investigation'}).count(),0);
  await page.click('#operations');
  const list = await page.locator('#operation option').allTextContents();
  assert.ok(list.every(text => text.endsWith(' · read')));
  assert.ok(!list.some(text => text.includes('browser_contexts')));
  assert.equal(cli('status').revision,revision);
});

test('an exact delivery count waits for a missing batch',async t => {
  const {cli,start,cleanup} = project();
  const signal = {name:'completed',target:'worker-1',clock:'producer'};
  const completion = {...signal,start_ns:100,end_ns:200,batches:2,method:'exact',collection:'complete'};
  const {id} = cli('contribute',{request:'last-arrived',source:'requests',delivery:'last',sequence:1,close:false,
    rows:[{...signal,event_id:'b',time_ns:155}],completion});
  const {page,close} = await gui(start);
  t.after(async () => { await close(); cleanup(); });
  await page.locator('nav button[data-id="' + id + '"]').click();
  await page.locator('#results table').waitFor();
  await page.selectOption('#view','exact_count');
  await page.fill('#criteria',JSON.stringify({op:'exact_count',completion:'last'}));
  await page.click('#apply');
  await page.locator('#summary').getByText('exact false').waitFor();
  const read = async () => JSON.parse(await page.textContent('#raw'));
  assert.deepEqual((await read()).result.coverage.missing,[0]);
  assert.deepEqual((await read()).rows,[]);
  cli('contribute',{request:'first-arrived',id,source:'requests',delivery:'first',sequence:0,close:true,
    rows:[{...signal,event_id:'a',time_ns:145}]});
  await page.click('#update');
  await page.locator('#summary').getByText('exact true').waitFor();
  assert.deepEqual((await read()).rows,[{count:2}]);
});

test('timeline keeps producer ticks separate from scaled Unix time and reopens the selected interval', async t => {
  const {cli,start,cleanup} = project();
  cli('contribute',{request:'clocks',source:'independent',title:'two clocks',rows:[
    {kind:'pulse',unix_ms:1760000000000},
    {kind:'pulse',source_ns:19,unix_ns:'1760000000000000123'}
  ]});
  const {page,close} = await gui(start);
  t.after(async () => { await close(); cleanup(); });
  await page.locator('nav button').filter({hasText:'two clocks'}).click();
  await page.locator('#revision').filter({hasText:'frozen'}).waitFor();
  await page.selectOption('#view','timeline');
  await page.click('#apply');
  await page.getByLabel('observation at 1760000000000000000',{exact:true}).waitFor();
  assert.equal(await page.locator('.mark').count(),2);
  await page.getByLabel('observation at 19',{exact:true}).click();
  await page.locator('#chart h3').filter({hasText:'producer-local'}).locator('xpath=following-sibling::div[contains(@class,"tools")][1]').getByText('inspect interval').click();
  await page.locator('.mark').nth(1).waitFor({state:'detached'});
  assert.equal(await page.locator('.mark').count(),1);
  await page.getByLabel('observation at 19',{exact:true}).waitFor();
});

test('timeline keeps read windows, sampling gaps and exact track identity through zoom and save', async t => {
  const {cli,start,cleanup} = project();
  const shape = {kind:'sample',name:'load',worker:[1,'a'],sampling_period_ns:10};
  const receipt = cli('contribute',{request:'timing',source:'external',title:'coverage control',rows:[
    {...shape,time_ns:12,time_bounds:[10,12]},
    {...shape,time_ns:52,time_bounds:[50,52],sampling_last_gap:{after_ns:12,before_ns:50,missed:2}},
    {...shape,time_ns:52,worker:[1,'b']},
    {...shape,time_ns:52,task:null},
    {kind:'span',name:'unfinished',start_ns:42,end_ns:null},
    {kind:'pulse',time_bounds:[100,103]},
    {kind:'custom',note:'untimed'}
  ]});
  const {page,close} = await gui(start);
  t.after(async () => { await close(); cleanup(); });
  await page.locator('nav button').filter({hasText:'coverage control'}).click();
  await page.locator('#revision').filter({hasText:'frozen'}).waitFor();
  await page.click('#expression summary');
  await page.fill('#criteria',JSON.stringify({op:'timeline',where:{kind:['sample','span','pulse','custom']}}));
  await page.selectOption('#view','timeline');
  await page.click('#apply');
  const gap = page.getByRole('button',{name:'sampling gap after 12 and before 50 ns · missed 2'});
  await gap.waitFor();
  assert.equal(await page.locator('.mark').count(),6);
  assert.equal(await page.locator('.mark.uncertain').count(),3);
  assert.equal(await page.locator('.mark.incomplete').count(),1);
  assert.match(await page.textContent('#summary'),/untimed 1/);
  assert.match(await page.textContent('#chart'),/requested every 10 ns/);
  await page.getByLabel('observation bounded by 100 and 103').press('Enter');
  assert.match(await page.textContent('#evidence'),/"at": null/);
  await gap.press('Enter');
  assert.match(await page.textContent('#evidence'),/"missed": 2/);
  const track = page.locator('.track').filter({has:gap});
  const tools = track.locator('xpath=following-sibling::div[contains(@class,"tools")][1]');
  for (const name of ['zoom in','pan left','zoom out','reset']) {
    await tools.getByRole('button',{name,exact:true}).press('Enter');
    assert.ok(await gap.isVisible());
  }
  await track.getByLabel('observation at 52').press('Enter');
  assert.equal(await tools.getByLabel('interval start').inputValue(),'50');
  assert.equal(await tools.getByLabel('interval end').inputValue(),'53');
  await tools.getByText('inspect interval').press('Enter');
  await gap.waitFor({state:'detached'});
  assert.equal(await page.locator('.mark').count(),1);
  const query = JSON.parse(await page.inputValue('#criteria'));
  assert.deepEqual(query.where.kind,['sample','span','pulse','custom']);
  assert.deepEqual(query.track.worker,[1,'a']);
  assert.deepEqual(query.interval,[50,53]);
  const answer = cli('query',{id:receipt.id,revision:receipt.revision,query});
  assert.equal(answer.rows.length,1);
  await page.click('#save');
  await page.getByLabel('title',{exact:true}).fill('read window');
  await page.click('#submit');
  const saved = page.locator('nav button').filter({hasText:'read window'});
  await saved.waitFor();
  const item = cli('get',{id:await saved.getAttribute('data-id')});
  assert.deepEqual(item.result.rows,answer.rows);
});

test('relationships follow one endpoint and temporal overlap stays separate',async t => {
  const {cli,start,cleanup} = project();
  const receipt = cli('contribute',{title:'same labels',request:'a',source:'timer',rows:[
    {name:'span',time_ns:10,end_ns:20,clock:'host',producer:'a',links:[{type:'send',from:0,to:'peer'}]},
    {name:'job',time_ns:19,clock:'host',producer:'b',links:[{type:'receive',from:'peer',to:1}]},
    {name:'other',time_ns:15,clock:'device'}
  ]});
  const {page,close} = await gui(start);
  t.after(async () => {await close();cleanup();});
  const raw = async () => JSON.parse(await page.textContent('#raw'));
  await page.locator('nav button[data-id="' + receipt.id + '"]').click();
  await page.locator('#results tr').filter({hasText:'span'}).getByRole('button').click();
  await page.getByRole('button',{name:'check temporal overlap'}).click();
  await page.getByText(/1 definite .*1 unrelated clocks/).waitFor();
  assert.equal((await raw()).rows[0].basis,'temporal overlap');
  await page.getByRole('button',{name:'open reference span'}).click();
  await page.locator('#results tr').filter({hasText:'span'}).waitFor();
  await page.click('#previous');
  await page.getByText(/1 definite .*1 unrelated clocks/).waitFor();
  await page.selectOption('#view','relations');
  await page.click('#apply');
  await page.locator('#results tr').filter({hasText:'send'}).getByRole('button').click();
  await page.getByRole('button',{name:'follow to in scope'}).click();
  await page.getByText(/reported · 1 scopes/).waitFor();
  assert.equal((await raw()).rows.length,1);
  await page.locator('#results tr').filter({hasText:'send'}).getByRole('button').click();
  await page.getByRole('button',{name:'find to across scopes'}).click();
  await page.getByText(/multiple candidate scopes/).first().waitFor();
  assert.equal((await raw()).rows.length,2);
});

test('search opens the matching field and observation at the searched revision',async t => {
  const {cli,start,cleanup} = project();
  const record = cli('contribute',{request:'search',source:'runtime',rows:[
    {stack:[{name:'unrelated'}]},
    {stack:[{name:'named function',file:'source.cpp'}]}
  ]});
  const {page,close} = await gui(start);
  t.after(async () => {await close();cleanup();});
  await page.locator('nav button[data-id="' + record.id + '"]').waitFor();
  await page.uncheck('#monitor');
  await page.fill('#search','named function');
  await page.locator('#find').getByText('find',{exact:true}).click();
  await page.locator('nav').getByText(/stack\/0\/name/).waitFor();
  cli('contribute',{request:'later',source:'runtime',rows:[{name:'named function'}]});
  await page.getByRole('button',{name:/read match /}).click();
  await page.locator('#summary pre').getByText('named function').waitFor();
  await page.getByRole('button',{name:/matching observation /}).click();
  await page.locator('#results tr').filter({hasText:'named function'}).waitFor();
  const result = JSON.parse(await page.textContent('#raw'));
  assert.equal(result.revision,record.revision);
  assert.equal(result.rows.length,1);
  assert.equal(result.rows[0].stack[0].file,'source.cpp');
});
