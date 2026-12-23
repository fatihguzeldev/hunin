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
  await page.getByRole('button',{name:'review recording'}).click();
  await page.click('#submit');
  const active = page.locator('nav button').filter({hasText:/active|accepted/}).first();
  await active.waitFor();
  id = await active.getAttribute('data-id');
  await active.click();
  await page.locator('#live strong').first().waitFor();
  assert.equal(await page.getByRole('button',{name:'terminate workload'}).count(),0);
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
