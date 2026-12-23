// Run after cargo build, with playwright-core and Chromium available.
const { chromium } = require('playwright-core');
const { spawn, execFileSync } = require('node:child_process');
const { mkdtempSync, rmSync } = require('node:fs');
const { tmpdir } = require('node:os');
const { join } = require('node:path');
const { once } = require('node:events');
const assert = require('node:assert/strict');
const test = require('node:test');

test('inspect and save a pinned stack selection from a live workspace', async t => {
  const dir = mkdtempSync(join(tmpdir(), 'hunin-gui-'));
  t.after(() => rmSync(dir,{force:true,recursive:true}));
  const binary = process.env.HUNIN_BIN ?? join(__dirname,'../../target/debug/hunin');
  const args = ['--project',dir];
  const cli = (op, input = {}) => JSON.parse(execFileSync(binary,[...args,op,'--json',JSON.stringify(input)]));
  cli('init');
  const receipt = cli('contribute',{
    request:'one',source:'independent',title:'test recording',
    rows:[
      {kind:'sample',time_ns:25,value:12,unit:'ns',stack:['main','work','work'],note:'<script>throw Error()</script>'},
      {kind:'sample',time_ns:30,value:6,unit:'ns',stack:['main','other']}
    ]
  });
  const server = spawn(binary,[...args,'gui']);
  t.after(async () => {
    if (server.kill()) await once(server,'exit');
  });
  const url = (await once(server.stdout,'data'))[0].toString().trim();
  assert.match(url,/^http:\/\/127\.0\.0\.1:\d+\/#/);
  const response = await fetch(new URL('/api',url),{method:'POST',body:'{}'});
  assert.equal(response.status,403);
  const browser = await chromium.launch({executablePath:process.env.HUNIN_CHROMIUM});
  t.after(() => browser.close());
  const page = await browser.newPage();
  page.setDefaultTimeout(5000);
  const errors = [];
  page.on('pageerror',e => errors.push(e.message));
  await page.goto(url);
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
  assert.deepEqual(errors,[]);
});
