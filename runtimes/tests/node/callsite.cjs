'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { test } = require('node:test');
const { pathToFileURL } = require('node:url');
const callsite = require('../../helpers/node/callsite.cjs');

function fixture(t) {
  const dir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'hunin-site-')));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  function write(file, source) {
    const name = path.join(dir, file);
    fs.mkdirSync(path.dirname(name), { recursive: true });
    fs.writeFileSync(name, source);
    return name;
  }
  return { write, site: callsite(path.join(dir, 'workload.cjs')) };
}

test('reports the app caller through synchronous and awaited driver code', async (t) => {
  const { write, site } = fixture(t);
  write(
    'node_modules/driver.js',
    'exports.query = site => site(); exports.later = async site => { await 0; return site(); };',
  );
  const run = require(write(
    'src/list.js',
    `const driver = require('driver');
    module.exports = async site => [
      driver.query(site),
      await driver.later(site),
    ];`,
  ));
  const prior = Object.getOwnPropertyDescriptor(Error, 'prepareStackTrace');
  let touched = false;
  const get = () => {
    touched = true;
    throw Error('application hook');
  };
  Object.defineProperty(Error, 'prepareStackTrace', { configurable: true, get });
  let locations;
  try {
    locations = await run(site);
    assert.equal(Object.getOwnPropertyDescriptor(Error, 'prepareStackTrace').get, get);
  } finally {
    if (prior) Object.defineProperty(Error, 'prepareStackTrace', prior);
    else delete Error.prepareStackTrace;
  }
  assert.equal(touched, false);
  assert.deepEqual(locations, ['src/list.js:3:14', 'src/list.js:4:7']);
});

test('skips the observer itself when the workload directory contains the helper', () => {
  const site = callsite(path.join(__dirname, '..', '..', 'workload.cjs'));
  assert.match(site(), /^tests\/node\/callsite\.cjs:\d+:\d+$/);
});

test('file urls are relative and exclude query strings and fragments', async (t) => {
  const { write, site } = fixture(t);
  const url = pathToFileURL(write('src/esm.mjs', 'export default site => site();'));
  assert.equal((await import(url)).default(site), 'src/esm.mjs:1:24');
  assert.equal((await import(url + '?private#name')).default(site), null);
});

test('omits dependencies, unrelated frames, eval and unsafe or long names', (t) => {
  const { write, site } = fixture(t);
  assert.equal(site(), null);
  for (const name of ['node_modules/driver.js', 'src/private!.js', 'x'.repeat(161) + '.js']) {
    assert.equal(require(write(name, 'module.exports = site => site();'))(site), null);
  }
  const source = write('src/private.js', '');
  assert.equal(eval('site()\n//# sourceURL=' + source), null);
});
