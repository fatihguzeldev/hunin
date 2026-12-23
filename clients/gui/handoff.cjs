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
  return {read, close: async () => {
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
    assert.deepEqual(live.rows.map(row => row.name),['work','work','checksum']);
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
    await page.selectOption('#source','go.cpu');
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
    assert.deepEqual(recording.summary.checks.map(c => [c.name,c.actual,c.passed]).sort(),
      [['exit_code',0,true],['sdk.checksum',1777,true],['stdout','1777\n',true]]);
    const args = {id:selection.input,revision:selection.view,source:selection.source,query:selection.query};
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
