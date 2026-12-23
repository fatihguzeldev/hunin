// Connect only to the headless test browser created by js_cost.py. The
// randomly named browser endpoint lives in that fixture's private profile.
import fs from 'node:fs';
const [file, url] = process.argv.slice(2);
const [port,path] = fs.readFileSync(file,'utf8').trim().split('\n');
if (!/^\d+$/.test(port) || !/^\/devtools\/browser\/[\da-f-]+$/i.test(path)) throw Error('unexpected endpoint');

async function request(path,method,params={}) {
  const client=new WebSocket('ws://127.0.0.1:'+port+path);
  try {
    return await new Promise((resolve,reject) => {
      client.onerror = () => reject(Error('headless browser disconnected'));
      let sent = false;
      client.onopen = () => {
        client.send(JSON.stringify({id:1,method,params}));
        sent = true;
      };
      // Closing the fixture can close the socket before the response.
      // The parent separately requires the exact child's successful exit.
      client.onclose = () => {
        if (sent && method === 'Browser.close') resolve();
        else reject(Error('headless browser closed before replying'));
      };
      client.onmessage = event => {
        const reply=JSON.parse(event.data);
        if (reply.id===1) reply.error ? reject(Error(reply.error.message)) : resolve(reply.result);
      };
    });
  } finally {
    client.close();
  }
}

if (url) {
  const {targetId}=await request(path,'Target.createTarget',{url});
  if (!/^[\da-f]+$/i.test(targetId)) throw Error('unexpected page identity');
  for (let n=0;n<50;n++) {
    const result=await request('/devtools/page/'+targetId,'Page.getFrameTree');
    const frame=result.frameTree.frame;
    if (frame.url===url && frame.loaderId) {
      console.log(JSON.stringify({target:targetId,loader:frame.loaderId,port:Number(port)}));
      process.exit(0);
    }
    await new Promise(done=>setTimeout(done,20));
  }
  throw Error('fixture page unavailable');
}
await request(path,'Browser.close');
