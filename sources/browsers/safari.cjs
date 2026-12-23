'use strict';

// Operate one new automation session. No window enumeration, existing
// session attachment, Safari process termination or configuration changes.
const fs = require('node:fs');
const path = require('node:path');
const net = require('node:net');
const {spawn, execFileSync} = require('node:child_process');
const {setTimeout: delay} = require('node:timers/promises');

const url = new URL(process.argv[2]);
const file = process.env.HUNIN_SAFARI_TIMELINE;
const started = performance.now();
const budget = Number(process.env.HUNIN_PREPARATION_MS);
const controller = new AbortController();
const tools = {timeout:1500, maxBuffer:65536, encoding:'utf8'};
const driver = '/usr/bin/safaridriver';
const host = '127.0.0.1';
const parent = process.ppid;
let child, port, route;
const ensure = (ok, message) => { if (!ok) throw Error(message); };
function remaining() {
    const ms = Math.trunc(budget - (performance.now() - started));
    ensure(ms > 0 && process.ppid === parent && parent !== 1, 'Safari preparation expired');
    return ms;
}

async function request(method,path,data,timeout,cleanup=false) {
    const signal = AbortSignal.timeout(timeout);
    const response = await fetch('http://' + host + ':' + port + path, {
        method, redirect:'error', headers:{'Content-Type':'application/json'},
        signal:cleanup ? signal : AbortSignal.any([signal,controller.signal]),
        body:data === undefined ? undefined : JSON.stringify(data)
    });
    const parts = [];
    let length = 0;
    for await (const part of response.body) {
        length += part.length;
        ensure(length <= 4*1024*1024,'WebDriver response too large');
        parts.push(part);
    }
    const {value} = JSON.parse(Buffer.concat(parts,length).toString());
    ensure(response.ok && !value?.error, 'Safari WebDriver failure ' + String(value?.error || response.status));
    return value;
}

function assertAppleService() {
    const pids = new Set(execFileSync('/usr/sbin/lsof',
        ['-nP','-iTCP:'+port,'-sTCP:LISTEN','-t'],tools).trim().split(/\s+/));
    const [pid] = pids;
    ensure(pids.size===1 && /^\d+$/.test(pid),'Ambiguous SafariDriver endpoint');
    const image = execFileSync('/bin/ps',['-p',pid,'-o','comm='],tools).trim();
    ensure(fs.realpathSync(image) === process.env.HUNIN_SAFARI_SERVICE,
           'Unexpected SafariDriver service executable');
    ensure(child.exitCode===null && child.signalCode===null,'Owned SafariDriver exited');
}

async function start() {
    ensure(url.hostname===host && url.protocol==='http:' && url.pathname.endsWith('/index.html'),
        'Expected isolated Hunin loopback page');
    const instrument = fs.existsSync(path.join(__dirname,'acorn.cjs'));
    if (instrument) {
        const transform = require('./instrument.cjs');
        for (const name of ['probe.js','worker.js']) {
            if (!fs.existsSync(path.join(__dirname,name))) continue;
            const manifest=transform(name);
            fs.appendFileSync(file,JSON.stringify({pid:process.pid,kind:'event',
                name:'instrumented_script',script:name,manifest,entry_budget_per_context:1024})+'\n');
        }
    }
    const lease = net.createServer();
    await new Promise((resolve,reject) => lease.once('error',reject).listen(0,host,resolve));
    port = lease.address().port;
    await new Promise(resolve => lease.close(resolve));
    remaining();
    controller.signal.throwIfAborted();
    child = spawn(driver,['--port',String(port)],{stdio:['ignore','ignore','inherit']});
    child.on('error',error => controller.abort(error));
    for (;;) {
        ensure(child.exitCode===null && child.signalCode===null,'SafariDriver unavailable');
        try {
            if ((await request('GET','/status',undefined,remaining())).ready) break;
            throw Error('SafariDriver busy');
        } catch (error) {
            if (error.cause?.code !== 'ECONNREFUSED') throw error;
            await delay(30);
        }
    }
    assertAppleService();
    // A cancelled session creation still needs its returned ID for cleanup.
    const session = await request('POST','/session',
        {capabilities:{alwaysMatch:{browserName:'safari'}}},remaining(),true);
    ensure(/^[a-zA-Z0-9-]{1,128}$/.test(session.sessionId),'Invalid WebDriver session');
    route = '/session/' + session.sessionId;
    ensure(session.capabilities.browserName.toLowerCase()==='safari','Unexpected browser');
    await request('POST',route+'/timeouts',{script:10000,pageLoad:15000},remaining());
    if (fs.existsSync(path.join(__dirname,'identify-browser'))) {
        const image = fs.realpathSync('/Applications/Safari.app/Contents/MacOS/Safari');
        const rows = execFileSync('/bin/ps',['-axo','pid=,comm='],{...tools, maxBuffer:2<<20}).split('\n');
        const candidates = rows.map(row=>row.match(/^\s*(\d+)\s+(.+?)\s*$/))
            .filter(match=>match && match[2]===image);
        ensure(candidates.length===1,'No unique shared Safari application instance');
        fs.writeFileSync(path.join(__dirname,'browser-pid'),candidates[0][1],{flag:'wx'});
    }
    fs.writeFileSync(process.env.HUNIN_READY,
        'Safari '+session.capabilities.browserVersion,{flag:'wx'});
    for (;;) {
        remaining();
        controller.signal.throwIfAborted();
        if (fs.existsSync(process.env.HUNIN_GO) &&
            fs.readFileSync(process.env.HUNIN_GO,'utf8')==='release') break;
        await delay(5);
    }
    await request('POST',route+'/url',{url:url.href},17000);
    const wait = path.join(__dirname,'wait-mark');
    if (fs.existsSync(wait)) {
        const mark = fs.readFileSync(wait,'utf8');
        const ready = await request('POST',route+'/execute/async',{
            args:[url.href,mark], script:`
                const [url, mark, done] = arguments;
                const end = performance.now()+9000;
                function check() {
                    if (location.href!==url || performance.now()>=end) return done(false);
                    if (performance.getEntriesByName(mark,'mark').length) return done(true);
                    setTimeout(check,10);
                }
                check();
            `
        },11000);
        ensure(ready===true,'Safari workload completion mark unavailable');
    }
    const result = await request('POST',route+'/execute/sync',{
        args:[url.href], script:`
            if (location.href !== arguments[0] || document.readyState !== 'complete')
                throw Error('Unexpected document');
            const all = performance.getEntries();
            return {
                context: globalThis[Symbol.for('hunin.browser.context')] || 'document-1',
                origin_ms:performance.timeOrigin, end_ms:performance.now(),
                output:document.body.innerText.slice(0,1048577),
                dropped:Math.max(0,all.length-4096),
                entries:all.slice(0,4096).map(e => ({
                    type:e.entryType, start_ms:e.startTime, duration_ms:e.duration,
                    label:e.name.replace(location.href.slice(0,location.href.lastIndexOf('/')+1),'./').slice(0,256),
                    initiator:e.initiatorType || null, transfer_bytes:e.transferSize ?? null
                }))
            };
        `
    },12000);
    ensure(result.output.length<=1048576,'DOM output exceeds limit');
    process.stdout.write(result.output+'\n');
    const records = result.entries.map(entry=>JSON.stringify({
        pid:process.pid, pid_scope:'WebDriver coordinator only', kind:'event',
        name:entry.type, scope:'automation_document', origin_ms:result.origin_ms,
        context:result.context, clock:'performance.now/' + result.context,
        start_ns:Math.round(entry.start_ms*1e6), end_ns:Math.round((entry.start_ms+entry.duration_ms)*1e6),
        browser:session.capabilities.browserVersion, ...entry
    }));
    records.push(JSON.stringify({pid:process.pid,kind:'event',name:'timeline_end',
        scope:'automation_document',end_ms:result.end_ms,entries:result.entries.length,
        dropped:result.dropped,complete:result.entries.length>0 && !result.dropped}));
    fs.appendFileSync(file,records.join('\n')+'\n');
}

async function main() {
    const monitor = setInterval(() => {
        if (process.ppid !== parent) controller.abort();
    },100);
    process.on('SIGTERM',()=>controller.abort());
    try { await start(); }
    finally {
        clearInterval(monitor);
        try {
            if (route) {
                assertAppleService();
                await request('DELETE',route,undefined,3000,true);
            }
        } finally {
            if (child?.pid && child.exitCode===null && child.signalCode===null) {
                const force = setTimeout(()=>child.kill('SIGKILL'),1000);
                child.once('exit',()=>clearTimeout(force));
                child.kill('SIGTERM');
            }
        }
    }
}
main().catch(error=>{ console.error(error.message); process.exitCode=1; });
