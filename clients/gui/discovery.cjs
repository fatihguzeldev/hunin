// Each test opens an isolated headless page and exercises passive GUI operations.
const { project, gui } = require('./session.cjs');
const assert = require('node:assert/strict');
const { existsSync } = require('node:fs');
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
  await item.getByRole('button',{name:'plan with python.memory'}).click();
  assert.deepEqual((await draft()).plan,{mode:'prepared',argv:[],sources:['python.memory']});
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
  await page.click('#submit');
  await page.getByRole('button',{name:'review recording'}).waitFor();
  const preview = JSON.parse(await page.textContent('#raw'));
  assert.equal(preview.effects.launches,0);
  assert.equal(preview.effects.instruments.shared_activity,true);
  assert.equal(preview.effects.instruments.mode,'system');
  assert.equal(cli('status').recordings.length,0);
  assert.ok(!requests.some(r => r.operation === 'record'));
});
