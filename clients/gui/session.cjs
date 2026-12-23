// Tests drive the distributed binary with a fresh project, browser and server per case.
// Playwright reads PWDEBUG at import and its inspector overrides headless:true.
process.env.PWDEBUG = '0';
delete process.env.SELENIUM_REMOTE_URL;
const { chromium } = require('playwright-core');
const { spawn, execFileSync } = require('node:child_process');
const { mkdtempSync, rmSync } = require('node:fs');
const { tmpdir } = require('node:os');
const { join } = require('node:path');
const { once } = require('node:events');
const assert = require('node:assert/strict');

function project() {
  const dir = mkdtempSync(join(tmpdir(), 'hunin-gui-'));
  const executable = process.platform === 'win32' ? 'hunin.exe' : 'hunin';
  const binary = process.env.HUNIN_BIN ?? join(__dirname,'../../target/debug',executable);
  const args = ['--project',join(dir,'project')];
  const cli = (op, input = {}) => JSON.parse(execFileSync(binary,[...args,op,'--json','-'],{
    input: JSON.stringify(input),maxBuffer:32*1024*1024,timeout:30000,stdio:'pipe'
  }));
  const start = (op,env) => spawn(binary,[...args,op],{env:{...process.env,...env}});
  cli('init');
  return {dir,cli,start,cleanup: () => rmSync(dir,{force:true,recursive:true})};
}

async function gui(start) {
  const server = start('gui');
  const errors = [];
  let browser;
  const close = async () => {
    if (server.exitCode === null && !server.killed) {
      const exited = once(server,'exit');
      server.kill();
      await exited;
    }
    await browser?.close();
    assert.deepEqual(errors,[]);
  };
  try {
    const url = (await once(server.stdout,'data'))[0].toString().trim();
    assert.match(url,/^http:\/\/127\.0\.0\.1:\d+\/#/);
    const response = await fetch(new URL('/api',url),{method:'POST',body:'{}'});
    assert.equal(response.status,403);
    browser = await chromium.launch({headless:true,executablePath:process.env.HUNIN_CHROMIUM});
    const page = await browser.newPage();
    page.setDefaultTimeout(8000);
    page.on('pageerror',e => errors.push(e.message));
    await page.goto(url);
    return {page,close};
  } catch (err) {
    await close();
    throw err;
  }
}

module.exports = {project, gui};
