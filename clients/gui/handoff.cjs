// Build and measure the supplied Go sample once with an independent entry log.
// The barrier keeps the profile pending until the test has read both live sources.
const { project, gui } = require('./session.cjs');
const { execFileSync } = require('node:child_process');
const { writeFileSync, readFileSync, existsSync } = require('node:fs');
const { createHash } = require('node:crypto');
const { join } = require('node:path');
const { createInterface } = require('node:readline');
const { once } = require('node:events');
const { setTimeout: delay } = require('node:timers/promises');
const assert = require('node:assert/strict');
const test = require('node:test');

async function mcp(start) {
  const child = start('mcp');
  const lines = createInterface({input:child.stdout})[Symbol.asyncIterator]();
  let id = 0;
  async function rpc(method,params) {
    child.stdin.write(JSON.stringify({jsonrpc:'2.0',id:++id,method,params})+'\n');
    const reply = JSON.parse((await lines.next()).value);
    assert.equal(reply.id,id);
    assert.equal(reply.error,undefined);
    return reply.result;
  }
  await rpc('initialize',{protocolVersion:'2025-11-25',clientInfo:{name:'handoff',version:'1'},capabilities:{}});
  child.stdin.write('{"jsonrpc":"2.0","method":"notifications/initialized"}\n');
  async function call(name,args) {
    const result = await rpc('tools/call',{name,arguments:args});
    const text = result.content[0].text;
    assert.equal(result.isError,false,text);
    return JSON.parse(text);
  }
  const read = async (name,args) => {
    const first = await call(name,args);
    if (first.next?.name !== 'read_response') return first;
    let offset = 0;
    let text = '';
    do {
      const part = await call('read_response',{...first.next.arguments,arguments:args,offset});
      text += part.fragment;
      offset = part.next_offset;
    } while (offset != null);
    return JSON.parse(text);
  };
  const reject = async (name,args) => {
    const response = await rpc('tools/call',{name,arguments:args});
    assert.equal(response.isError,true);
    return response.content[0].text;
  };
  return {read,reject, close: async () => {
    const exited = once(child,'exit');
    child.stdin.end();
    assert.equal((await exited)[0],0);
  }};
}

function prepare(cli, dir) {
  const guide = cli('sdk',{language:'go'});
  const probe = guide.files['probe.go'];
  guide.files['probe.go'] = probe.replace('n := 0',`
    f, err := os.OpenFile("entries",os.O_APPEND|os.O_CREATE|os.O_WRONLY,0600)
    if err != nil { panic(err) }
    if _, err := fmt.Fprintln(f, os.Getpid()); err != nil { panic(err) }
    if err := f.Close(); err != nil { panic(err) }
    n := 0`).replace('if err = finish()',`
    deadline := time.Now().Add(10*time.Second)
    for {
        if _, err := os.Stat("finish"); err == nil { break }
        if time.Now().After(deadline) { panic("profile barrier expired") }
        time.Sleep(time.Millisecond)
    }
    if err = finish()`);
  for (const [path,source] of Object.entries(guide.files)) writeFileSync(join(dir,path),source);
  const [go,...args] = guide.build;
  execFileSync(go,args,{cwd:dir});
  return {...guide.plan,cwd:dir};
}

async function waitForLiveChecksum(cli) {
  for (let i=0; i<150; i++) {
    const item = cli('status').recordings[0];
    if (item) {
      const rows = cli('query',{id:item.id,source:'sdk'}).rows;
      if (rows.some(row => row.name === 'checksum')) return {id:item.id,rows};
    }
    await delay(30);
  }
  assert.fail('no checksum published before exit');
}

function nativeWeights(path) {
  const dump = execFileSync('go',['tool','pprof','-raw',path],{encoding:'utf8'});
  const samples = dump.split('Samples:')[1].split('Locations')[0];
  assert.match(samples,/samples\/count\s+cpu\/nanoseconds/);
  const locations = new Set([...dump.matchAll(/^\s*(\d+): .*?\bmain\.measuredLoop\s/gm)].map(m => m[1]));
  let count = 0, total = 0, inclusive = 0;
  for (const [,n,ns,ids] of samples.matchAll(/^\s*(\d+)\s+(\d+):[ \t]+([\d \t]+)$/gm)) {
    count += Number(n);
    total += Number(ns);
    if (ids.trim().split(/\s+/).some(id => locations.has(id))) inclusive += Number(ns);
  }
  assert.ok(count > 0 && total > 0 && inclusive > 0, dump);
  return {count,total,inclusive};
}

test('one Go execution survives a GUI → MCP → CLI handoff', {timeout:60000}, async t => {
  const {dir,cli,start,cleanup} = project();
  t.after(cleanup);
  const plan = prepare(cli,dir);
  const method = {cases:[{name:'probe',plan}],repetitions:1,budget:1,
    checks:[{field:'stdout',equals:'1777\n',due:'trial'}]};
  const preview = cli('schedule',{method});
  const log = join(dir,'entries');
  assert.equal(existsSync(log),false);
  const exp = cli('experiment',{request:'one',method,preview});
  let live;
  try {
    live = await waitForLiveChecksum(cli);
    assert.equal(cli('get',{id:live.id}).status,'active');
    assert.equal(cli('query',{id:live.id,source:'go.cpu'}).rows.length,0);
    const metrics = cli('query',{id:live.id,source:'process'});
    assert.ok(metrics.provisional && metrics.rows.length > 0);
    assert.deepEqual(live.rows.map(row => [row.kind,row.name]),[
      ['start','work'],['end','work'],['custom','batch'],['value','checksum']
    ]);
    assert.deepEqual(live.rows[2].value,{items:1});
    assert.equal(live.rows[2].fields['value.items'].unit,'count');
    assert.equal(live.rows.at(-1).value,1777);
    assert.equal(metrics.rows[0].pid,live.rows.at(-1).pid);
  } finally {
    writeFileSync(join(dir,'finish'),'');
  }
  const done = cli('wait',{id:exp.id,timeout_ms:10000});
  assert.equal(done.status,'complete');
  assert.deepEqual(done.links,[live.id]);

  const {page,close} = await gui(start);
  try {
    await page.locator('nav button[data-id="' + exp.id + '"]').click();
    await page.locator('#results tbody button').first().click();
    await page.getByRole('button',{name:'open recording',exact:true}).click();
    await page.locator('#revision').filter({hasText:'frozen'}).waitFor();
    await page.getByRole('button',{name:'inspect decoded rows'}).click();
    await page.locator('#revision').filter({hasText:'original'}).waitFor();
    assert.equal(await page.inputValue('#source'),'go.cpu');
    await page.selectOption('#view','paths');
    await page.fill('#measure','cpu/nanoseconds');
    await page.click('#apply');
    await page.locator('.frame').filter({hasText:'main.measuredLoop'}).first().press('Enter');
    await page.getByRole('button',{name:'focus subtree'}).click();
    await page.getByRole('button',{name:'filter this path'}).click();
    await page.waitForFunction(() => JSON.parse(document.getElementById('criteria').value).path != null);
    await page.getByRole('button',{name:'back',exact:true}).click();
    await page.waitForFunction(() => JSON.parse(document.getElementById('criteria').value).path == null);
    await page.click('#save');
    await page.getByLabel('title',{exact:true}).fill('weighted cpu paths');
    await page.click('#submit');
    await page.locator('nav button').filter({hasText:'weighted cpu paths'}).waitFor();
    await page.getByRole('button',{name:'new investigation'}).click();
    await page.getByLabel('title',{exact:true}).fill('where did the loop spend time?');
    await page.getByLabel(/weighted cpu paths/).check();
    await page.getByLabel(/experiment/).check();
    await page.click('#submit');
    await page.locator('nav button').filter({hasText:'where did the loop'}).waitFor();
  } finally {
    await close();
  }

  const before = cli('status').revision;
  const agent = await mcp(start);
  try {
    const found = await agent.read('status',{search:'where did the loop'});
    const question = await agent.read('get',{id:found.investigations[0].id});
    assert.ok(question.links.includes(exp.id));
    const selection = await agent.read('get',{id:question.links.find(id => id !== exp.id)});
    assert.equal(selection.input,live.id);
    assert.equal(selection.source,'go.cpu');
    const recipe = await agent.read('get',{id:exp.id});
    assert.deepEqual(recipe.method,method);
    const recording = await agent.read('get',{id:live.id});
    assert.equal(selection.artifact,recording.originals[0].id);
    assert.deepEqual(recording.summary.checks.map(c => [c.name,c.actual,c.passed]).sort(),
      [['exit_code',0,true],['sdk.checksum',1777,true],['stdout','1777\n',true]]);
    const args = {id:selection.input,revision:selection.view,source:selection.source,artifact:selection.artifact,query:selection.query};
    const paths = await agent.read('query',args);
    assert.deepEqual(paths,cli('query',args));
    assert.deepEqual(paths.rows,selection.result.rows);
    const loops = paths.rows.filter(row => row.frame.name === 'main.measuredLoop');
    assert.ok(loops.length > 0);
    const ref = loops[0].refs[0];
    const material = await agent.read('original',{id:live.id,artifact:ref._artifact});
    assert.equal(material.next_offset,null);
    const bytes = Buffer.from(material.base64,'base64');
    assert.equal(createHash('sha256').update(bytes).digest('hex'),recording.originals[0].sha256);
    const file = join(dir,'evidence.pprof');
    writeFileSync(file,bytes);
    const native = nativeWeights(file);
    assert.equal(paths.result.total,native.total);
    assert.equal(loops.reduce((n,p) => n+p.inclusive,0),native.inclusive);
    assert.equal(cli('query',{...args,query:{op:'ranking',measure:'samples/count'}}).result.total,native.count);
    assert.equal(cli('status').revision,before);
    assert.equal(readFileSync(log,'utf8'),recording.summary.execution.pid+'\n');
    t.diagnostic(JSON.stringify(native));
  } finally {
    await agent.close();
  }
});

test('discover a nested measure across sources and reopen both contributing rows',async t => {
  const {cli,start,cleanup} = project();
  const units = {'queue.delay':'ns'};
  const first = cli('contribute',{title:'timer',source:'timer',request:'n',rows:[
    ...[0,7,7,null].map(delay => ({queue:{delay},units})),{units}
  ]});
  const cycles = cli('contribute',{title:'counter',source:'counter',request:'c',rows:[
    {queue:{delay:7},units:{'queue.delay':'cycles'}}
  ]});
  const agent = await mcp(start);
  const {page,close} = await gui(start);
  t.after(async () => { await close(); await agent.close(); cleanup(); });
  const raw = async () => JSON.parse(await page.textContent('#raw'));
  const settle = async op => page.waitForFunction(op =>
    JSON.parse(document.querySelector('#raw').textContent).result?.op === op,op);
  await page.locator('nav button').filter({hasText:'timer'}).click();
  await settle('rows');
  await page.selectOption('#view','fields');
  await page.click('#members');
  await page.getByLabel(/counter/).check();
  await page.click('#submit');
  await settle('fields');
  const args = {id:first.id,also:[cycles.id],revision:cycles.revision};
  const fields = await agent.read('query',{...args,query:{op:'fields'}});
  assert.deepEqual(await raw(),fields);
  assert.deepEqual(fields.rows.filter(r => r.path === 'queue.delay').map(r => r.unit).sort(),['cycles','ns']);
  await page.locator('#results tr').filter({hasText:'queue.delay'}).filter({hasText:'timer'}).first().getByRole('button').click();
  await page.getByRole('button',{name:'explicit null'}).click();
  await settle('rows');
  assert.equal((await raw()).rows[0].queue.delay,null);
  await page.click('#previous');
  await settle('fields');
  await page.locator('#expression summary').click();
  const query = {op:'count',where:{'queue.delay':{min:7,unit:'ns'}},group_by:'queue.delay'};
  await page.fill('#criteria',JSON.stringify(query));
  await page.click('#apply');
  await page.locator('#notice.error').waitFor();
  assert.match(await page.textContent('#notice'),/unit/);
  await page.selectOption('#source','timer');
  await page.click('#apply');
  await settle('count');
  const grouped = await agent.read('query',{...args,source:'timer',query});
  assert.deepEqual(grouped,cli('query',{...args,source:'timer',query}));
  assert.deepEqual(await raw(),grouped);
  assert.equal(grouped.rows.length,1);
  assert.equal(grouped.rows[0].count,2);
  for (const ref of grouped.rows[0].refs) {
    await page.locator('#results button').first().click();
    await page.getByRole('button',{name:'observation ' + ref._row.slice(0,10)}).click();
    await settle('rows');
    assert.equal((await raw()).rows[0]._row,ref._row);
    await page.click('#previous');
    await settle('count');
  }
  await page.click('#save');
  await page.getByLabel('title',{exact:true}).fill('matching nanoseconds');
  await page.click('#submit');
  await page.locator('nav button').filter({hasText:'matching nanoseconds'}).waitFor();
  const stored = (await agent.read('status')).selections[0];
  assert.deepEqual(stored.links,[first.id,cycles.id]);
  assert.deepEqual((await agent.read('get',{id:stored.id})).result.rows,grouped.rows);
  for (const [filter,n] of [[0,1],[null,1],[{present:false},1],[{present:true},4]]) {
    const selection = {...args,source:'timer',query:{op:'rows',where:{'queue.delay':filter}}};
    const expected = cli('query',selection);
    assert.equal(expected.rows.length,n);
    assert.deepEqual(await agent.read('query',selection),expected);
  }
});

test('field grants keep units and provisional counts without private declarations',async t => {
  const {dir,start,cleanup,cli} = project();
  const fields = {'queue.delay':{unit:'ns',meaning:'private interpretation',additive:false}};
  const receipt = cli('contribute',{request:'sample',source:'timer',rows:[
    ...[0,7,7,null].map(delay => ({queue:{delay},fields})),{fields}
  ]});
  const policy = join(dir,'access.json');
  writeFileSync(policy,JSON.stringify({
    project:receipt.project,items:{[receipt.id]:{sources:{timer:['queue.delay']}}}
  }));
  const scoped = op => start(op,{HUNIN_SCOPE_FILE:policy});
  const agent = await mcp(scoped);
  const {page,close} = await gui(scoped);
  t.after(async () => { await close(); await agent.close(); cleanup(); });
  const raw = async () => JSON.parse(await page.textContent('#raw'));
  const settle = async op => page.waitForFunction(op =>
    JSON.parse(document.getElementById('raw').textContent || '{}').result?.op === op,op);
  await page.locator('nav button[data-id="' + receipt.id + '"]').click();
  await settle('rows');
  assert.equal((await raw()).rows[0].units['queue.delay'],'ns');
  assert.match(await page.textContent('#summary'),/provisional · restricted view/);
  await page.selectOption('#view','fields');
  await page.click('#apply');
  await settle('fields');
  const delay = (await raw()).rows.find(r => r.path === 'queue.delay');
  assert.deepEqual([delay.present,delay.null,delay.absent,delay.unit],[4,1,1,'ns']);
  assert.equal((await page.textContent('body')).includes('private interpretation'),false);
  const query = {op:'count',group_by:'queue.delay',where:{'queue.delay':{min:7,unit:'ns'}}};
  await page.selectOption('#view',query.op);
  await page.locator('#expression summary').click();
  await page.fill('#criteria',JSON.stringify(query));
  await page.click('#apply');
  await settle('count');
  assert.deepEqual(await raw(),await agent.read('query',{id:receipt.id,query}));
  assert.equal((await raw()).rows[0].count,2);
  await page.selectOption('#view','total');
  await page.fill('#criteria',JSON.stringify({field:'queue.delay'}));
  await page.click('#apply');
  await page.locator('#notice.error').waitFor();
  assert.match(await page.textContent('#notice'),/requires complete source access/);
  assert.equal((await raw()).result.op,'count');
  assert.equal((await page.textContent('body')).includes('private interpretation'),false);
});

test('handoff of a paged file selection between GUI, MCP and CLI', async t => {
  const {dir,cli,start,cleanup} = project();
  const path = join(dir,'data.json');
  writeFileSync(path,JSON.stringify([{n:1,secret:'filtered'},{n:2},{n:3}]));
  const {page,close} = await gui(start);
  t.after(async () => {await close();cleanup();});
  const agent = await mcp(start);
  t.after(() => agent.close());
  const inspect = {path,format:'json',limit:1,query:{where:{n:{min:2}}}};
  const before = cli('status');
  const proof = (await agent.read('inspect',inspect)).inspection;
  await page.getByRole('button',{name:'inspect a file'}).click();
  await page.fill('#arguments',JSON.stringify(inspect));
  await page.click('#submit');
  const summary = page.locator('#summary');
  await summary.getByText('2 matching observations across all pages').waitFor();
  await page.locator('#actions').getByText('next page').click();
  await page.locator('#results').getByText('3',{exact:true}).first().waitFor();
  await page.getByText('save with original',{exact:true}).click();
  assert.match(await page.textContent('#fields'),/entire original.*every decoded observation/);
  await page.click('#close');
  assert.equal(before.revision,cli('status').revision);
  await page.getByText('save selected rows only',{exact:true}).click();
  assert.match(await page.textContent('#fields'),/external file/);
  const draft = JSON.parse(await page.inputValue('#arguments'));
  assert.deepEqual(draft.inspection,proof);
  assert.equal(draft.project,before.project);
  await page.getByLabel('title',{exact:true}).fill('two rows');
  await page.click('#submit');
  await summary.getByText('2 selected · 2 retained · 1 omitted').waitFor();
  const receipt = cli('request',{request:draft.request});
  const item = await agent.read('get',{id:receipt.id});
  assert.deepEqual(item.result.rows.map(row => row.n),[2,3]);
  assert.equal(cli('space').original_payload_bytes,0);
  const whole = await agent.read('save_inspection',{...draft,request:'whole',retention:'original'});
  assert.equal(cli('get',{id:whole.recording}).originals[0].sha256,proof.sha256);
});

test('temporary profile paths disclose scope and open only verified file inputs',async t => {
  const {dir,cli,start,cleanup} = project();
  const path = join(dir,'sample.json');
  const rows = Array.from({length:10},(_,i) => ({kind:'sample',value:i+1,unit:'ns',
      time_ns:100+i,stack:['main','child'],refs:[{_index:999}],id:'untrusted'}));
  writeFileSync(path,JSON.stringify(rows));
  const profile = {path,format:'json',limit:1,query:{op:'paths',measure:'samples/ns'}};
  const revision = cli('status').revision;
  const expected = cli('inspect',profile);
  const agent = await mcp(start);
  const {page,close} = await gui(start);
  t.after(async () => {await close();await agent.close();cleanup();});
  await page.getByRole('button',{name:'inspect a file'}).click();
  await page.fill('#arguments',JSON.stringify(profile));
  await page.click('#submit');
  await page.locator('#summary').getByText(/partial page/).waitFor();
  assert.match(await page.textContent('#summary'),/samples\/ns.*total 55.*observed weights only/);
  await page.locator('.frame').first().press('Enter');
  await page.getByRole('button',{name:'next references'}).click();
  await page.getByRole('button',{name:'file observation 9'}).click();
  const args = JSON.parse(await page.inputValue('#arguments'));
  assert.deepEqual(args,{format:'json',path,sha256:expected.sha256,decoded:expected.decoded,index:9,pointer:''});
  const read = await agent.read('read_inspection',args);
  assert.equal(JSON.parse(Buffer.from(read.base64,'base64')).value,10);
  writeFileSync(path,'[]');
  await page.click('#submit');
  await page.locator('#notice.error').waitFor();
  assert.equal(cli('status').revision,revision);
});

test('field actions keep separate recordings of the same source and generation',async t => {
  const {cli,start,cleanup} = project();
  const deliver = (title,unit,n) => cli('contribute',{request:title,title,source:'timer',generation:'worker',
    rows:[{duration:n,fields:{duration:{unit,meaning:title}}}]});
  const a = deliver('elapsed','ns',2);
  const b = deliver('ticks','cycles',8);
  const {page,close} = await gui(start);
  t.after(async () => {await close();cleanup();});
  const settle = async op => page.waitForFunction(op =>
    JSON.parse(document.querySelector('#raw').textContent).result?.op === op,op);
  await page.locator('nav button[data-id="' + a.id + '"]').click();
  await settle('rows');
  await page.selectOption('#view','fields');
  await page.click('#members');
  await page.getByLabel(/ticks/).check();
  await page.click('#submit');
  await settle('fields');
  const duration = page.locator('#results tr').filter({has:page.getByText('duration',{exact:true})});
  assert.equal(await duration.count(),2);
  await duration.filter({hasText:'cycles'}).getByRole('button').click();
  await page.getByRole('button',{name:'group by duration'}).click();
  await settle('count');
  const count = JSON.parse(await page.textContent('#raw'));
  assert.deepEqual(count.subjects.map(item => item.id),[b.id]);
  assert.deepEqual(count.result.selection.where,{and:[{_generation:'worker'}]});
  assert.deepEqual(count.rows.map(item => item.group.duration),[8]);
});

test('reevaluation pins a fresh answer and keeps its historical predecessor', async t => {
  const {cli,start,cleanup} = project();
  const record = cli('contribute',{request:'open',source:'samples',close:false,rows:[{value:1}]});
  const prior = cli('save',{request:'one',title:'before',id:record.id,revision:record.revision,query:{op:'total'}});
  cli('contribute',{request:'more',id:record.id,source:'samples',close:false,rows:[{value:2}]});
  const agent = await mcp(start);
  const {page,close} = await gui(start);
  t.after(async () => {await close();await agent.close();cleanup();});
  const preview = await agent.read('reevaluate',{id:prior.id});
  await page.locator('nav button[data-id="' + prior.id + '"]').click();
  await page.getByRole('button',{name:'apply to latest'}).click();
  await page.locator('#summary').getByText(/1 inputs added/).waitFor();
  await page.getByRole('button',{name:'change details'}).click();
  assert.deepEqual(JSON.parse(await page.textContent('#evidence')),preview.changes);
  await page.click('#save');
  const payload = JSON.parse(await page.inputValue('#arguments'));
  assert.equal(payload.revision,preview.revision);
  assert.equal(payload.id,prior.id);
  cli('contribute',{request:'last',id:record.id,source:'samples',rows:[{value:9}]});
  await page.getByLabel('title',{exact:true}).fill('after');
  await page.click('#submit');
  await page.locator('#title').getByText(/save_reevaluation/).waitFor();
  const receipt = cli('request',{request:payload.request});
  const saved = await agent.read('get',{id:receipt.id});
  assert.equal(saved.previous,prior.id);
  assert.equal(saved.result.rows[0].value,3);
  assert.equal((await agent.read('get',{id:prior.id})).result.rows[0].value,1);
  assert.equal((await agent.read('reevaluate',{id:saved.id})).answer.rows[0].value,12);
});

test('retained debug file can be selected, checked and reopened',{skip:process.platform !== 'darwin'},async t => {
  const {cli,dir,start,cleanup} = project();
  t.after(cleanup);
  const run = (exe,...args) => execFileSync(exe,args,{cwd:dir,encoding:'utf8'});
  writeFileSync(join(dir,'unit.c'),'int named_frame(int x) {return x+1;}\n');
  run('cc','-g','-dynamiclib','unit.c','-o','unit');
  const pc = run('nm','unit').match(/^([0-9a-fA-F]+) T _named_frame$/m)[1];
  const uuid = run('dwarfdump','--uuid','unit').match(/UUID: (\S+)/)[1];
  const symbols = cli('import',{request:'debug',title:'unit debug',format:'macho-debug',
    path:join(dir,'unit.dSYM/Contents/Resources/DWARF/unit')});
  const path = join(dir,'sample.txt');
  writeFileSync(path,'Report Version: 7\nCall graph:\n    2 Thread_1\n    + 2 ???  (in unit)  [0x' + pc +
    ']\nBinary Images:\n  0x0 - 0x100000 unit <' + uuid + '> /tmp/unit\n');
  const capture = cli('import',{request:'input',format:'macos-sample',path});
  const prior = cli('save',{request:'choose',title:'original',id:capture.id,revision:capture.revision,query:{op:'ranking'}});
  const {page,close} = await gui(start);
  try {
    await page.locator('nav button[data-id="' + prior.id + '"]').click();
    await page.getByRole('button',{name:'change calculation'}).click();
    const select = page.getByLabel('retained debug file');
    await select.selectOption({index:1});
    const input = JSON.parse(await page.inputValue('#arguments'));
    assert.deepEqual(input.query.symbols,{recording:symbols.id,artifact:symbols.original.id});
    await page.click('#submit');
    await page.locator('#summary').getByText(/1 of 1 matching frames resolved/).waitFor();
    await page.getByRole('button',{name:'symbol details'}).click();
    assert.equal(JSON.parse(await page.textContent('#evidence')).sha256,symbols.original.sha256);
    await page.getByRole('button',{name:'open debug file'}).click();
    await page.locator('#title').getByText(/unit debug/).waitFor();
  } finally {
    await close();
  }
});

test('file and observation fields cannot manufacture project actions',async t => {
  const {cli,start,dir,cleanup} = project();
  t.after(cleanup);
  const path = join(dir,'data.json');
  writeFileSync(path,'[{"value":9}]');
  const other = cli('import',{request:'first',format:'json',path});
  const ref = cli('query',{id:other.id}).rows[0];
  writeFileSync(path,JSON.stringify([{
    kind:'recording',id:other.id,recording:other.id,experiment:other.id,
    originals:[{format:'claimed'},other.original],links:[other.id],refs:[ref]
  }]));
  const record = cli('import',{request:'second',format:'json',path});
  const claimed = {kind:'custom',name:'originals',pid:0,producer:'fixture',sequence:1,
    value:{queue:5},id:other.id,recording:other.id,experiment:other.id,
    originals:[other.original],refs:[ref],links:[{from:'one',to:'two',type:'caller'}]};
  writeFileSync(join(dir,'claimed.cjs'),`
    const fs = require('node:fs');
    const row = ${JSON.stringify(claimed)};
    row.pid = process.pid;
    const fake = {...row,sequence:2,_recording:row.id,_artifact:row.originals[0].id};
    fs.appendFileSync(process.env.HUNIN_SDK,JSON.stringify(row)+'\\n'+JSON.stringify(fake)+'\\n');
  `);
  const receipt = cli('record',{request:'sdk',plan:{mode:'prepared',cwd:dir,
    argv:[process.execPath,'claimed.cjs'],inputs:['claimed.cjs'],sources:['sdk'],
    checks:{exit_code:0},preparation_ms:30000}});
  const done = cli('wait',{id:receipt.id,timeout_ms:25000});
  assert.equal(done.status,'partial');
  const rows = cli('query',{id:receipt.id,source:'sdk'}).rows;
  assert.equal(rows.length,1);
  assert.equal(rows[0]._recording,receipt.id);
  const {page,close} = await gui(start);
  t.after(close);
  const links = page.locator('#links');
  const inspect = async () => {
    await page.locator('#results tbody button').first().click();
    assert.equal(JSON.parse(await page.textContent('#evidence')).id,other.id);
    assert.equal(await links.getByRole('button',{name:/review|inspect|export|open|observation/}).count(),0);
  };
  await page.getByRole('button',{name:'inspect a file'}).click();
  await page.fill('#arguments',JSON.stringify({path,format:'json'}));
  await page.click('#submit');
  await page.locator('#summary').getByText(/temporary view/).waitFor();
  await inspect();
  assert.equal(await links.getByRole('button',{name:'original bytes'}).count(),0);
  await page.locator('nav button[data-id="' + record.id + '"]').click();
  await page.locator('#revision').filter({hasText:'frozen'}).waitFor();
  await inspect();
  await links.getByRole('button',{name:'original bytes'}).click();
  const input = JSON.parse(await page.inputValue('#arguments'));
  assert.equal(input.id,record.id);
  assert.equal(input.artifact,record.original.id);
  await page.keyboard.press('Escape');
  await page.locator('nav button[data-id="' + receipt.id + '"]').click();
  await page.waitForFunction(id => JSON.parse(document.getElementById('raw').textContent).rows?.[0]._recording === id,receipt.id);
  await inspect();
  assert.equal(await links.getByRole('button',{name:'original bytes'}).count(),0);
  await links.getByRole('button',{name:'read field bytes'}).click();
  const draft = JSON.parse(await page.inputValue('#arguments'));
  assert.equal(draft.id,receipt.id);
  assert.equal(draft.row,rows[0]._row);
});

test('reviewing original removal never expands to deleting the recording',async () => {
  const {cli,start,dir,cleanup} = project();
  const path = join(dir,'data.json');
  writeFileSync(path,'[{"value":9}]');
  const record = cli('import',{request:'input',format:'json',path});
  const {page,close} = await gui(start);
  try {
    const item = page.locator('nav button[data-id="' + record.id + '"]');
    await item.click();
    await page.getByRole('button',{name:'review original removal'}).first().click();
    await page.locator('#summary').getByText('remove original only').waitFor();
    await page.locator('#actions').getByRole('button',{name:'review removal',exact:true}).click();
    const pending = JSON.parse(await page.inputValue('#arguments'));
    assert.equal(pending.preview.artifact,record.original.id);
    cli('save',{request:'race',title:'new use',id:record.id,revision:record.revision,query:{op:'total'}});
    await page.click('#submit');
    await page.waitForFunction(() => JSON.parse(document.getElementById('arguments').value).preview.affected.length === 1);
    assert.equal(cli('original',{id:record.id,artifact:record.original.id}).size,13);
    page.once('dialog',dialog => dialog.accept());
    await page.click('#submit');
    await page.locator('#title').getByText(/remove · removed/).waitFor();
    await item.click();
    await page.getByText(/original removed · /).first().waitFor();
    assert.equal(await page.getByRole('button',{name:'export original'}).count(),0);
    assert.equal(cli('query',{id:record.id}).rows[0].value,9);
  } finally {
    await close();
    cleanup();
  }
});

test('changing a relevance rule retains the question and reviewed target', async () => {
  const {cli,start,cleanup} = project();
  const item = cli('knowledge',{category:'context',title:'inputs',request:'new',dependencies:{driver:'r1'}});
  const {page,close} = await gui(start);
  try {
    await page.locator('nav button[data-id="' + item.id + '"]').click();
    await page.getByRole('button',{name:'check relevance'}).click();
    await page.getByLabel('purpose',{exact:true}).fill('driver check');
    await page.getByLabel('target',{exact:true}).fill('production');
    const args = JSON.parse(await page.inputValue('#arguments'));
    args.current = {driver:'r2'};
    await page.fill('#arguments',JSON.stringify(args));
    await page.click('#submit');
    await page.locator('#summary').getByText(/driver .*r1.*→.*r2/).waitFor();
    await page.getByRole('button',{name:'save assessment'}).click();
    const save = JSON.parse(await page.inputValue('#arguments'));
    assert.equal(save.versions[item.id],item.revision);
    assert.equal(save.details.assessment.assessment,'changed');
    assert.equal(save.details.request.target,'production');
    await page.getByLabel('title',{exact:true}).fill('changed driver');
    await page.click('#submit');
    await page.locator('#title').getByText(/knowledge/).waitFor();
    const added = cli('request',{request:save.request});
    assert.equal(cli('get',{id:added.id}).details.assessment.current.driver,'r2');
  } finally {
    await close();
    cleanup();
  }
});

test('a cited premise and later correction remain distinct in both link directions', async t => {
  const {cli,start,cleanup} = project();
  const premise = cli('knowledge',{request:'premise',category:'context',title:'before',dependencies:{build:'1'}});
  const choice = cli('knowledge',{request:'choice',category:'decision',title:'choice',
    links:[premise.id],dependencies:{build:'1'}});
  const update = cli('knowledge',{request:'correction',id:premise.id,expected_version:premise.version,
    title:'after',reason:'changed build',dependencies:{build:'2'}});
  const agent = await mcp(start);
  const {page,close} = await gui(start);
  t.after(async () => {await close();await agent.close();cleanup();});
  const button = name => page.getByRole('button',{name,exact:true});
  const open = id => page.locator('nav button[data-id="' + id + '"]').click();
  const raw = async () => JSON.parse(await page.textContent('#raw'));
  await open(premise.id);
  await button('related work').click();
  await page.locator('#results tr').filter({hasText:'choice'}).getByRole('button').click();
  await button('open cited version').click();
  await page.locator('#title').getByText(/before.*historical/).waitFor();
  assert.equal((await raw()).version,premise.version);
  await open(choice.id);
  await button('related work').click();
  await page.locator('#results tr').filter({hasText:'after'}).getByRole('button').click();
  await button('open related item').click();
  await page.locator('#title').getByText(/after.*historical/).waitFor();
  assert.equal((await raw()).version,update.version);
  await page.fill('#search',JSON.stringify({project:choice.project,id:choice.id,revision:choice.version}));
  await page.click('#open');
  await button('check historical relevance').click();
  const input = JSON.parse(await page.inputValue('#arguments'));
  assert.equal(input.revision,choice.version);
  Object.assign(input,{purpose:'basis',target:'production',current:{build:'1'}});
  await page.fill('#arguments',JSON.stringify(input));
  await page.click('#submit');
  await page.locator('#summary .warning').filter({hasText:'historical assessment'}).waitFor();
  assert.equal((await raw()).assessment,'supported');
  assert.deepEqual(await raw(),await agent.read('relevance',input));
  await button('check latest relevance').click();
  await page.locator('#summary').getByText(/inconclusive/).waitFor();
  assert.deepEqual(await raw(),cli('relevance',{...input,revision:undefined}));
  await button('open cited premise ' + premise.id.slice(0,10)).click();
  await page.locator('#title').getByText(/before.*historical/).waitFor();
  assert.equal(cli('status').revision,update.revision);
});

test('recording refresh keeps its scope and exposes a removal receipt', async t => {
  const {cli,start,cleanup} = project();
  const add = (request,id) => cli('contribute',{request,id,source:'ticks',rows:[{event:request}],close:request==='done'});
  const owner = add('one');
  const {page,close} = await gui(start);
  t.after(async () => {await close();cleanup();});
  const raw = async () => JSON.parse(await page.textContent('#raw'));
  const button = name => page.getByRole('button',{name,exact:true});
  await page.locator('nav button[data-id="' + owner.id + '"]').click();
  await button('recording changes').click();
  await button('refresh changes').waitFor();
  const before = (await raw()).revision;
  add('unrelated');
  const done = add('done',owner.id);
  await button('refresh changes').click();
  await page.waitForFunction(r => JSON.parse(document.getElementById('raw').textContent).revision === r,done.revision);
  assert.deepEqual(await raw(),cli('changes',{id:owner.id,from:before}));
  const preview = cli('remove_preview',{id:owner.id});
  cli('remove',{id:owner.id,request:'delete',preview});
  await button('refresh changes').click();
  await page.locator('#results tr').filter({hasText:'removal'}).getByRole('button').click();
  const details = JSON.parse(await page.textContent('#evidence'));
  assert.equal(details.status,'removed');
  assert.equal(details.id,owner.id);
});

test('rolling stacks require an explicit save across GUI, CLI and MCP', {timeout:30000}, async t => {
  const {dir,cli,start,cleanup} = project();
  t.after(cleanup);
  const python = process.platform === 'win32' ? 'python' : 'python3';
  const plan = {mode:'prepared',cwd:dir,
    argv:[python,join(__dirname,'../../tests/fixtures/rolling.py')],
    sources:['process','python.wall'],interval_ms:25,rolling:{max_rows:230}};
  const {id} = cli('record',{request:'watch',plan});
  let agent, session, measured;
  try {
    agent = await mcp(start);
    session = await gui(start);
    const {page} = session;
    await page.locator('nav button[data-id="' + id + '"]').click();
    await page.locator('#live strong').first().waitFor();
    assert.match(await page.textContent('#summary'), /save an interval/);
    const metric = await agent.read('monitor',{id});
    const cpu = Object.values(metric.metrics).find(m => m.name === 'cpu_time');
    assert.equal(cpu.unit,'ns');
    assert.ok(cpu.target && cpu.scope && cpu.receipt_age_ns >= 0);
    assert.ok(['received within polling interval','stale'].includes(cpu.freshness));
    assert.doesNotMatch(JSON.stringify(metric),/"stack":|blocked|"_row":/);
    const before = cli('status');
    const query = {op:'ranking',leaf:'blocked'};
    const input = {id,source:'python.wall',query};
    const hint = /save a rolling interval before analysis/;
    assert.throws(() => cli('query',input), e => hint.test(e.stderr) && e.stdout.length === 0);
    assert.throws(() => cli('save',{...input,request:'cite',revision:before.revision,
      title:'buffered stacks'}), e => hint.test(e.stderr));
    const rejected = await agent.reject('query',input);
    assert.match(rejected,hint);
    assert.doesNotMatch(rejected,/"stack":|"_row":/);
    await page.selectOption('#view','ranking');
    await page.locator('#expression summary').click();
    await page.fill('#criteria',JSON.stringify(query));
    await page.click('#apply');
    await page.locator('#notice.error').waitFor();
    assert.match(await page.textContent('#notice'),hint);
    assert.equal(await page.locator('#results tbody tr').count(),0);
    assert.ok(await page.isDisabled('#save'));
    const status = cli('status');
    assert.equal(status.revision,before.revision);
    assert.deepEqual(status.recordings.map(r => r.id),[id]);
    assert.deepEqual(status.selections,[]);
    const follow = async test => {
      for (let i=0;i<100;i++) {
        const live = await agent.read('monitor',{id});
        if (test(live)) return live;
        await delay(45);
      }
      assert.fail('rolling collector stopped advancing');
    };
    const live = await follow(r => r.sources['python.wall'].last_ns > metric.last_ns + 250000000);
    const end = live.sources['python.wall'].last_ns;
    const request = cli('control',{id,action:'save',request:'freeze',start_ns:end-200000000,end_ns:end});
    const saved = cli('wait',{id:request.id,timeout_ms:5000}).outcome;
    assert.equal(saved.status,'saved');
    const args = {...input,id:saved.recording};
    const answer = cli('query',args);
    assert.equal(answer.result.measure,'wall/count');
    assert.ok(answer.result.total > 0);
    const rows = cli('query',{...args,query:{leaf:'blocked'}}).rows;
    measured = {rows,weight:answer.result.total};
    const expired = await follow(r => r.first_ns > end);
    assert.ok(expired.sources['python.wall'].evictions > 0);
    const reopened = await agent.read('query',args);
    assert.equal(reopened.result.total,answer.result.total);
    assert.deepEqual(reopened.rows,answer.rows);
  } finally {
    writeFileSync(join(dir,'release'),'');
    await agent?.close();
    await session?.close();
    cli('wait',{id,timeout_ms:5000});
  }
  const raw = readFileSync(join(dir,'witness'),'utf8').trim().split('\n').map(s => JSON.parse(s));
  const samples = measured.rows.map(row => raw[row.sequence-1]);
  assert.equal(samples.reduce((total,r) => total + r.value,0),measured.weight);
  assert.deepEqual(samples.map(r => r.stack),measured.rows.map(r => r.stack));
  assert.deepEqual(samples.map(r => r.source_ns),measured.rows.map(r => r.source_ns));
});

test('count references reopen the exact saved group, including omitted inputs',async t => {
  const {cli,start,cleanup} = project();
  const rows = Array.from({length:320},(_,i) => ({bucket:'selected',index:i}));
  rows.push({bucket:'other',index:5});
  const record = cli('contribute',{request:'input',source:'batch',rows,close:false});
  const query = {op:'count',group_by:'bucket',where:{index:{gte:2}}};
  const saved = cli('save',{request:'count',id:record.id,revision:record.revision,title:'saved group',query});
  cli('contribute',{request:'later',id:record.id,source:'batch',rows:[{bucket:'selected',index:999}]});
  const {page,close} = await gui(start);
  const agent = await mcp(start);
  t.after(async () => {await close();await agent.close();cleanup();});
  const settle = op => page.waitForFunction(op =>
    JSON.parse(document.getElementById('raw').textContent).result?.op === op,op);
  const raw = async () => JSON.parse(await page.textContent('#raw'));
  const link = name => page.locator('#links').getByRole('button',{name,exact:true});
  await page.locator('nav button[data-id="' + saved.id + '"]').click();
  await page.getByRole('button',{name:'reopen selection',exact:true}).click();
  await settle('count');
  const savedGroup = (await raw()).rows.find(row => row.group.bucket === 'selected');
  assert.equal(savedGroup.refs.length,318);
  await page.click('#apply');
  await page.waitForFunction(() => JSON.parse(document.getElementById('raw').textContent).rows.some(r => r.omitted_count > 0));
  const summary = (await raw()).rows.find(row => row.group.bucket === 'selected');
  assert.equal(summary.count,318);
  assert.ok(summary.omitted_count > 0);
  await page.locator('#results tr').filter({hasText:'selected'}).first().getByRole('button').click();
  await link('next references').click();
  await link('observation ' + summary.refs[8]._row.slice(0,10)).waitFor();
  await link('references for this group').click();
  await settle('references');
  const input = {id:record.id,revision:record.revision,query:JSON.parse(await page.inputValue('#criteria'))};
  assert.equal(await page.inputValue('#view'),'references');
  const ids = [];
  do {
    const response = await raw();
    assert.equal(response.revision,record.revision);
    assert.equal(response.result.included,318);
    assert.deepEqual(response,cli('query',input));
    assert.deepEqual(response,await agent.read('query',input));
    ids.push(...response.rows.map(row => row._row));
    if (!response.cursor) break;
    input.cursor = response.cursor;
    await page.click('#more');
    await page.waitForFunction(cursor => JSON.parse(document.getElementById('raw').textContent).cursor !== cursor,input.cursor);
  } while (true);
  assert.equal(new Set(ids).size,318);
  const last = ids.at(-1);
  await page.locator('#results tbody button').last().click();
  await link('open observation').click();
  await settle('rows');
  const row = (await raw()).rows[0];
  assert.equal(row._row,last);
  assert.equal(row.bucket,'selected');
  assert.ok(row.index >= 2 && row.index < 320);
  await page.locator('#results tbody button').first().click();
  await link('read field bytes').click();
  const draft = JSON.parse(await page.inputValue('#arguments'));
  assert.deepEqual(draft,{id:record.id,row:last,revision:record.revision,pointer:''});
  const exact = {...draft,pointer:'/index'};
  await page.fill('#arguments',JSON.stringify(exact));
  await page.click('#submit');
  await page.waitForFunction(() => JSON.parse(document.getElementById('raw').textContent).base64);
  assert.deepEqual(await raw(),await agent.read('read',exact));
});

test('active work has an independent authorized view during search and paging',async t => {
  const {cli,start,cleanup,dir} = project();
  const open = request => cli('contribute',{request,title:request,source:'metrics',close:false,rows:[{value:7}]});
  const first = open('former');
  const second = open('ongoing');
  for (let i=0;i<100;i++) cli('knowledge',{request:'item'+i,category:'context',title:'fixture '+i});
  const agent = await mcp(start);
  const {page,close} = await gui(start);
  t.after(async () => {await close();await agent.close();cleanup();});
  const args = {active_only:true,limit:1};
  const before = cli('status',args);
  assert.equal(before.total,2);
  const snapshot = ({revision,total,cursor,recordings}) => ({revision,total,cursor,recordings});
  assert.deepEqual(snapshot(await agent.read('status',args)),snapshot(before));
  const continuation = {...args,cursor:before.cursor};
  assert.throws(() => cli('status',{cursor:before.cursor}));
  assert.throws(() => cli('status',{...continuation,search:'ongoing'}));
  const latest = page.locator('#running [data-id="' + second.id + '"]');
  await latest.waitFor();
  await page.getByRole('button',{name:'more results'}).click();
  await page.locator('#latest').getByText(/history/).waitFor();
  await latest.waitFor();
  const done = cli('contribute',{request:'settled',id:first.id,source:'metrics',rows:[{value:8}]});
  assert.notEqual(done.revision,before.revision);
  await page.locator('nav button[data-id="' + first.id + '"]').click();
  await page.locator('#title').getByText(/active · historical/).waitFor();
  assert.equal(await page.locator('#actions').getByRole('button',{name:'wait'}).count(),0);
  await page.getByRole('button',{name:'open latest status'}).click();
  await page.locator('#title').getByText(/complete/).waitFor();
  await latest.getByRole('button').first().click();
  await page.locator('#title').getByText(/active/).waitFor();
  const updated = cli('contribute',{request:'more',id:second.id,source:'metrics',rows:[{value:19}],close:false});
  await page.check('#follow');
  await page.waitForFunction(rev => JSON.parse(document.getElementById('raw').textContent).revision === rev,updated.revision);
  assert.match(await page.textContent('#latest'),/history/);
  assert.equal(JSON.parse(await page.textContent('#raw')).rows.at(-1).value,19);
  const next = await agent.read('status',continuation);
  assert.equal(next.revision,before.revision);
  assert.equal(next.total,2);
  assert.notEqual(next.recordings[0].id,before.recordings[0].id);
  assert.equal(cli('status',args).total,1);
  await page.fill('#search','fixture 56');
  await page.locator('#find button').first().click();
  await page.locator('nav button').filter({hasText:'fixture 56'}).waitFor();
  await latest.waitFor();
  assert.equal(await page.locator('#running [data-id="'+first.id+'"]').count(),0);
  const policy = join(dir,'active-policy.json');
  writeFileSync(policy,JSON.stringify({project:second.project,items:{[second.id]:{sources:{metrics:['value']}}}}));
  const restricted = await mcp(op => start(op,{HUNIN_SCOPE_FILE:policy}));
  try {
    assert.equal((await restricted.read('status',args)).total,0);
  } finally {await restricted.close();}
});

test('inspect one authorized Chromium page only on confirmation and reuse the result after shutdown',async t => {
  const chromium = process.env.HUNIN_CHROMIUM;
  if (!chromium || !globalThis.WebSocket || process.getuid?.() === 0) {
    return t.skip('requires a sandboxed HUNIN_CHROMIUM headless fixture and Node WebSocket');
  }
  const {spawn} = require('node:child_process');
  const {pathToFileURL} = require('node:url');
  const {dir,start,cli,cleanup} = project();
  const {page,close} = await gui(start);
  const agent = await mcp(start);
  const profile = join(dir,'isolated');
  const file = join(dir,'selected.html');
  writeFileSync(file,`<iframe src="child.html"></iframe><script>
    globalThis.worker = new Worker(URL.createObjectURL(new Blob(['onmessage = () => {}'])));
    </script>`);
  writeFileSync(join(dir,'child.html'),'private child content');
  const browser = spawn(chromium,['--headless','--remote-debugging-port=0','--no-first-run',
    '--disable-extensions','--disable-background-networking','--user-data-dir='+profile,'about:blank'],{stdio:'ignore'});
  const exited = once(browser,'exit');
  t.after(async () => {
    if (browser.exitCode === null && browser.signalCode === null) browser.kill();
    await exited;
    await agent.close();
    await close();
    cleanup();
  });
  const endpoint = join(profile,'DevToolsActivePort');
  for (let i=0;i<100 && !existsSync(endpoint) && browser.exitCode === null;i++) await delay(50);
  const devtools = (...args) => execFileSync(process.execPath,
    [join(__dirname,'../../tests/cost/page.mjs'),endpoint,...args],{timeout:10000});
  const selection = JSON.parse(devtools(pathToFileURL(file).href));
  const operations = [];
  page.on('request',req => {
    if (req.url().endsWith('/api')) operations.push(req.postDataJSON());
  });
  await page.uncheck('#monitor');
  await page.getByRole('button',{name:'discover capabilities'}).click();
  await page.getByRole('button',{name:'choose a Chromium process'}).click();
  const owner = cli('discover').targets.processes.find(p => p.pid===browser.pid);
  await page.locator('#results tbody tr').filter({hasText:owner.lifetime})
    .filter({has:page.getByRole('cell',{name:String(owner.pid),exact:true})})
    .first().getByRole('button',{name:'inspect'}).click();
  const fields = page.locator('#fields');
  const draft = async () => JSON.parse(await page.inputValue('#arguments'));
  assert.equal((await draft()).pid,browser.pid);
  await fields.getByLabel('DevTools port').fill(String(selection.port));
  await fields.getByLabel('page target ID').fill(selection.target);
  await fields.getByLabel('include dedicated workers').check();
  assert.equal(operations.some(r => r.operation === 'browser_contexts'),false);
  assert.deepEqual(cli('status').inspections,[]);
  await page.getByRole('button',{name:'confirm browser_contexts'}).click();
  await page.getByRole('button',{name:'prepare worker preview'}).waitFor();
  const report = JSON.parse(await page.textContent('#raw'));
  assert.equal(report.status,'complete');
  assert.equal(report.result.contexts.length,3);
  assert.doesNotMatch(JSON.stringify(report),/selected\.html|child\.html|private child content|blob:|file:/);
  await page.getByRole('button',{name:'prepare frame preview'}).click();
  const plan = (await draft()).plan;
  assert.deepEqual(plan.browser_context,report.result.contexts[1].selection);
  assert.equal(plan.browser_context.loader,selection.loader);
  assert.equal(plan.lifetime,owner.lifetime);
  assert.equal(await fields.getByLabel('existing process id').isEditable(),false);
  assert.equal(operations.some(r => r.operation === 'preview'),false);
  await page.click('#submit');
  await page.getByRole('button',{name:'review recording'}).waitFor();
  assert.equal(operations.some(r => r.operation === 'record'),false);
  assert.equal(browser.exitCode,null);
  devtools();
  assert.equal((await exited)[0],0);
  const [request] = operations.filter(r => r.operation === 'browser_contexts');
  const retry = request.input;
  assert.deepEqual(cli('browser_contexts',retry),report);
  assert.deepEqual(await agent.read('browser_contexts',retry),report);
  assert.match(await agent.reject('browser_contexts',{...retry,workers:false}),/conflict/);
  await page.locator('nav button').filter({hasText:'Chromium page'}).click();
  await page.getByRole('button',{name:'prepare worker preview'}).waitFor();
  assert.equal(operations.filter(r => r.operation === 'browser_contexts').length,1);
  assert.equal(cli('request',{request:retry.request}).current_status,'complete');
  assert.equal(cli('status').inspections.length,1);
});
