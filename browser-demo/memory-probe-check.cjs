// Run allocator cases in fresh guests, without warming one from another case.
const {chromium} = require('playwright-core');
const {readFile} = require('node:fs/promises');
const assert = require('node:assert/strict');
const url = process.argv[2] || 'http://localhost:8080';
const modulePath = process.argv[3];
assert.ok(modulePath, 'Pass the memory-probe.wasm path after the server URL');
(async () => {
    const binary = await readFile(modulePath);
    const browser = await chromium.launch({executablePath:process.env.CHROMIUM || '/run/current-system/sw/bin/chromium',
        args:['--disable-dev-shm-usage']});
    const observations = {};
    try {
        for (const name of ['system-small-transfer','mimalloc-small-transfer','mimalloc-small-transfer-done']) {
            const page = await browser.newPage({viewport:{width:1600,height:720}});
            try {
                await page.route('**/manifest.json',route=>route.fulfill({json:{mode:'probe',module:'memory-probe.wasm'}}));
                await page.route('**/memory-probe.wasm',route=>route.fulfill({contentType:'application/wasm',body:binary}));
                await page.route('**/main.js',async route=> {
                    const response=await route.fetch();
                    const source=await response.text();
                    assert.equal(source.split('["--interactive"]').length,2,'Pinned probe argument entry');
                    await route.fulfill({response,body:source.replace('["--interactive"]',JSON.stringify([name]))});
                });
                await page.goto(url);
                await page.waitForFunction(()=>window.demo?.state === 'idle');
                await page.click('#start');
                await page.waitForFunction(()=>['passed','failed'].includes(demo.state),null,{timeout:90000});
                const result=await page.evaluate(()=>({state:demo.state,text:Array.from({length:demo.terminal.buffer.active.length},(_,i)=>
                    demo.terminal.buffer.active.getLine(i)?.translateToString(true)).join('')}));
                assert.equal(result.state,'passed',result.text);
                assert.match(result.text,/live_blocks=0/);
                const match=result.text.match(/before_kib=(\d+) after_kib=(\d+) growth_kib=(\d+)/);
                assert.ok(match,result.text);
                observations[name]={before_kib:Number(match[1]),after_kib:Number(match[2]),growth_kib:Number(match[3])};
                console.log(name,JSON.stringify(observations[name]));
            } finally { await page.close(); }
        }
    } finally { await browser.close(); }
})().catch(error=>{console.error(error);process.exitCode=1;});
