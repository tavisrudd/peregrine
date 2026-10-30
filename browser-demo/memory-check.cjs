// Observe fixed-data preview reuse in the direct Wasm viewer.
const {writeFile} = require('node:fs/promises');
const assert = require('node:assert/strict');
function reusesCapacity(memory) {
    return memory.length >= 3 && memory.every(Number.isFinite) &&
        memory.at(-1)-memory[1] <= 16*1024;
}

if (process.env.NODE_TEST_CONTEXT) {
    const {test} = require('node:test');
    const {spawnSync} = require('node:child_process');
    test('reuse requires finite peaks and bounded growth after warm-up', () => {
        for (let rounds=3; rounds<=25; rounds++) {
            const peaks = Array.from({length:rounds}, (_,i) => i*(16*1024+1));
            assert.equal(reusesCapacity(peaks), false, `growing peaks with ${rounds} rounds`);
            assert.equal(reusesCapacity(Array(rounds).fill(1024)), true);
            for (let round=0; round<rounds; round++) {
                const missing = Array(rounds).fill(1024);
                missing[round] = Math.max(...[]);
                assert.equal(reusesCapacity(missing), false, `missing samples in round ${round+1}`);
            }
        }
        assert.equal(reusesCapacity([1024, 1024]), false);
    });
    test('reuse option rejects two rounds before starting the browser', () => {
        const result = spawnSync(process.execPath, [__filename, '--rounds=2', '--require-reuse'], {
            encoding:'utf8', env:{...process.env, NODE_TEST_CONTEXT:''},
        });
        assert.notEqual(result.status, 0);
        assert.match(result.stderr, /--require-reuse requires at least 3 rounds/);
    });
} else {
const url = process.argv.slice(2).find(arg=>!arg.startsWith('--')) || 'http://localhost:18728';
const scrolling = process.argv.includes("--scroll");
const rounds = Number(process.argv.find(arg=>arg.startsWith('--rounds='))?.split('=')[1] || 3);
assert.ok(Number.isInteger(rounds) && rounds >= 2 && rounds <= 25, 'Use --rounds=2 through --rounds=25');
assert.ok(!process.argv.includes('--require-reuse') || rounds >= 3, '--require-reuse requires at least 3 rounds');
const {chromium} = require('playwright-core');
const marks = [];
function screen() {
    return Array.from({length:demo.terminal.rows}, (_,i) =>
        demo.terminal.buffer.active.getLine(i)?.translateToString(true)).join('\n');
}
(async () => {
    const browser = await chromium.launch({executablePath:'/run/current-system/sw/bin/chromium', headless:true,
        args:['--disable-dev-shm-usage']});
    let page;
    try {
        page = await browser.newPage({viewport:{width:process.argv.includes('--phone') ? 430 : 1100,height:720}});
        page.on('pageerror', error => console.error(error));
        if (process.argv.includes('--allocator-stats')) {
            await page.route('**/main.js', async route => {
                const response=await route.fetch();
                const body=(await response.text()).replace('COLORTERM: "truecolor",', 'COLORTERM: "truecolor", MIMALLOC_SHOW_STATS: "1",');
                await route.fulfill({response,body});
            });
        }
        await page.goto(url);
        await page.waitForFunction(() => window.demo?.state === 'idle');
        await page.click('#start');
        await page.waitForFunction(() => demo.screenReady === true, null, {timeout:90000});
        await page.keyboard.type('xd');
        await page.waitForFunction(() => Array.from({length:demo.terminal.rows}, (_,i) =>
            demo.terminal.buffer.active.getLine(i)?.translateToString(true)).join('\n').includes('Search:'));
        {
            await page.keyboard.type(!scrolling ? 'src/tui/' : 'src/tui.rs');
            await page.waitForTimeout(2000);
            console.log('PREVIEW', await page.evaluate(screen));
            const point = await page.evaluate(() => {
                const box = document.querySelector('.xterm-screen').getBoundingClientRect();
                for (let row=0; row<demo.terminal.rows; row++) {
                    const line=demo.terminal.buffer.active.getLine(row)?.translateToString(true) || '';
                    const col=line.indexOf('use ');
                    if (col>=0) return {x:box.x+(col+5)*box.width/demo.terminal.cols,y:box.y+(row+.5)*box.height/demo.terminal.rows};
                }
            });
            if (scrolling) {
                assert.ok(point, 'Source preview must contain visible Rust text');
                await page.mouse.move(point.x,point.y);
            }
        }
        await page.evaluate(() => {
            demo.lastOutput = performance.now();
            demo.frames = 0;
            demo.keyCount = 0; demo.inputs = [];
            demo.terminal.onData(data => { demo.inputs.push(data); if (!data.startsWith('\x1b[<') || /^\x1b\[<(64|65);/.test(data)) demo.keyCount++; });
            demo.terminal.parser.registerCsiHandler({prefix:'?',final:'l'}, params => {
                if (params.includes(2026)) { demo.lastOutput=performance.now(); demo.frames++; }
                return false;
            });
        });
        for (let round=0; round<rounds; round++) {
            for (const key of ['ArrowDown','ArrowUp']) {
              for (let step=0; step<20; step++) {
                const before = await page.evaluate(() => demo.frames);
                if (scrolling) await page.mouse.wheel(0,key === 'ArrowDown' ? 100 : -100);
                else await page.keyboard.press(key);
                await page.waitForFunction(before => demo.frames > before, before, {timeout:15000});
                await page.waitForFunction(() => performance.now()-demo.lastOutput > 100);
                if (process.env.PERE_MEMORY_SCREENSHOT && round === 0 && key === 'ArrowDown' && step === 19) {
                    await page.screenshot({path:process.env.PERE_MEMORY_SCREENSHOT});
                }
            }
            }
            marks.push(await page.evaluate(() => demo.keyCount));
            console.log('ROUND',round+1,'keys',marks.at(-1));
        }
        await page.keyboard.press('Alt+x');
        await page.waitForFunction(() => Array.from({length:demo.terminal.rows}, (_,i) =>
            demo.terminal.buffer.active.getLine(i)?.translateToString(true)).join('\n').includes('M-x'));
        await page.keyboard.type('interaction-stats-dump');
        await page.keyboard.press('Enter');
        await page.waitForFunction(() => Array.from({length:demo.terminal.rows}, (_,i) =>
            demo.terminal.buffer.active.getLine(i)?.translateToString(true)).join('\n').includes('Saved interaction'),null,{timeout:20000});
        const report = await page.evaluate(async () => {
            const result = await demo.sandbox.command('rg',['--no-config','--no-mmap','--color=never','--no-line-number','^',
                '/workspace/home/.local/state/peregrine/interaction-stats-1-1.json']).run({outputBytes:16*1024*1024,timeoutMs:20000});
            return JSON.parse(result.text());
        });
        if (process.env.PERE_MEMORY_REPORT) await writeFile(process.env.PERE_MEMORY_REPORT,JSON.stringify(report));
        if (scrolling) {
            const commands = report.retained_event_contexts.records.filter(record => record.type === 'command');
            for (const name of ['preview-scroll-down','preview-scroll-up']) {
                assert.ok(commands.filter(record => record.mode === 'minibuffer' && record.name === name).length >= rounds*20,
                    `Observed real preview command: ${name}`);
            }
        }
        const commands = new Map(report.retained_event_contexts.records
            .filter(record=>record.type === 'command').map(record=>[record.event_id,record.name]));
        const samples = report.recent_samples.filter(sample =>
            sample.kind === (scrolling ? 'wheel' : 'key') &&
            (scrolling || ['menu-next','menu-previous'].includes(commands.get(sample.event_id))))
            .sort((a,b)=>a.event_id-b.event_id).slice(0,marks.at(-1));
        assert.equal(samples.length,marks.at(-1));
        const memory = Array.from({length:rounds}, (_,round) => {
            const group=samples.slice(round ? marks[round-1] : 0,marks[round]).map(sample=>sample.memory_kib).filter(Boolean);
            return Math.max(...group);
        });
        const latencies = samples.map(sample => sample.completed_result_us).filter(value=>value !== null).sort((a,b)=>a-b);
        const percentile = fraction => latencies[Math.min(latencies.length-1,Math.floor(latencies.length*fraction))];
        console.log(JSON.stringify({rounds,key_marks:marks,round_peak_kib:memory,source:report.memory.source,
            presented:latencies.length,p50_us:percentile(.5),p95_us:percentile(.95),p99_us:percentile(.99)}));
        if (process.argv.includes('--require-reuse')) {
            assert.ok(reusesCapacity(memory), 'Every round needs a finite memory peak and repeated fixed-data preview cycles must reuse capacity after warm-up');
        }
        if (process.argv.includes('--allocator-stats')) {
            await page.keyboard.press('Control+g');
            await page.keyboard.type('q');
            await page.waitForFunction(()=>['passed','failed'].includes(demo.state),null,{timeout:30000});
            console.log('ALLOCATOR STATS',await page.evaluate(()=>Array.from({length:demo.terminal.buffer.active.length},(_,i)=>
                demo.terminal.buffer.active.getLine(i)?.translateToString(true)).join('\n')));
        }
    } catch (error) { console.error(error); if (page) console.error('LAST SCREEN',await page.evaluate(screen)); if(page) console.error('INPUTS',await page.evaluate(() => demo.inputs)); throw error; }
    finally { await browser.close(); }
})().catch(() => process.exitCode=1);

}
