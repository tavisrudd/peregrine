// Run with NODE_PATH pointing at an external playwright-core installation.
const {chromium} = require('playwright-core');
const {mkdir} = require('node:fs/promises');
const {resolve} = require('node:path');
const assert = require('node:assert/strict');

const url = process.argv.slice(2).find(arg => !arg.startsWith('--')) || 'http://127.0.0.1:8080';
const output = resolve(process.env.PERE_BROWSER_SCREENSHOTS || `${process.env.HOME}/.cache/peregrine/scratch/browser-demo`);
const probe = process.argv.includes('--probe');
function snapshot() {
    return {state: demo.state, stage: demo.stage, cleanupStage: demo.cleanupStage, spawnMs: demo.spawnMs, exitCode: demo.exitCode, cols: demo.terminal.cols, rows: demo.terminal.rows,
        text: Array.from({length: demo.terminal.buffer.active.length}, (_,i) =>
            demo.terminal.buffer.active.getLine(i)?.translateToString(true)).join('\n')};
}
async function waitSearchMatches(page) {
    await page.waitForFunction(() => Array.from({length:demo.terminal.rows}, (_,i) =>
        demo.terminal.buffer.active.getLine(i)?.translateToString(true)).join('\n')
        .match(/[1-9]\d*\/[1-9]\d*\s+Isearch/));
}
async function waitText(page, text, timeout = 25000) {
    await page.waitForFunction((text) => {
        const term = demo.terminal;
        return demo.state === 'failed' || Array.from({length: term.buffer.active.length}, (_,i) =>
            term.buffer.active.getLine(i)?.translateToString(true)).join('\n').includes(text);
    }, text, {timeout}).catch(async error => {
        console.error('LAST SCREEN', JSON.stringify(await page.evaluate(snapshot)));
        await page.screenshot({path: `${output}/failure.png`});
        throw error;
    });
    const result = await page.evaluate(snapshot);
    assert.notEqual(result.state, 'failed', JSON.stringify(result));
}
async function dimensions(page, cols, rows) {
    for (let attempt = 0; attempt < 8; attempt++) {
        const size = await page.evaluate(() => {
            const box = document.querySelector('.xterm-screen').getBoundingClientRect();
            return {cols:demo.terminal.cols, rows:demo.terminal.rows, cw:box.width/demo.terminal.cols, ch:box.height/demo.terminal.rows};
        });
        if (size.cols === cols && size.rows === rows) return;
        const viewport = page.viewportSize();
        await page.setViewportSize({width:Math.round(viewport.width+(cols-size.cols)*size.cw), height:Math.round(viewport.height+(rows-size.rows)*size.ch)});
        await page.waitForTimeout(100);
    }
    assert.deepEqual(await page.evaluate(() => [demo.terminal.cols,demo.terminal.rows]), [cols,rows]);
}
async function clickText(page, label, modifiers = []) {
    const target = await page.evaluate(label => {
        const term = demo.terminal;
        const rect = document.querySelector('.xterm-screen').getBoundingClientRect();
        for (let row = 0; row < term.rows; row++) {
            const line = term.buffer.active.getLine(term.buffer.active.viewportY + row)?.translateToString(true) || '';
            const col = line.indexOf(label);
            if (col >= 0) return {x:rect.x+(col+label.length/2)*rect.width/term.cols, y:rect.y+(row+.5)*rect.height/term.rows};
        }
    }, label);
    assert.ok(target, `Visible terminal label: ${label}`);
    for (const modifier of modifiers) await page.keyboard.down(modifier);
    try { await page.mouse.click(target.x, target.y); }
    finally { for (const modifier of modifiers) await page.keyboard.up(modifier); }
}
async function reset(page) {
    await Promise.all([page.waitForNavigation({waitUntil:'load'}), page.click('#reset')]);
    await page.waitForFunction(() => window.demo?.state === 'idle');
    assert.equal(page.workers().length, 0, 'Reset releases every runtime worker');
    console.log('RESET idle; no runtime workers');
}
(async () => {
    await mkdir(output, {recursive: true});
    const browser = await chromium.launch({executablePath: process.env.CHROMIUM || '/run/current-system/sw/bin/chromium', headless:true,
        args:['--disable-dev-shm-usage']});
    try {
        const page = await browser.newPage({viewport:{width:1100,height:720}});
        page.on('console', item => { if (['error','warning'].includes(item.type())) console.error(item.type(), item.text()); });
        page.on('pageerror', error => { console.error('PAGE ERROR', error.stack || String(error)); void page.evaluate(() => { demo.state = "failed"; }).then(() => page.evaluate(snapshot)).then(value => console.error(JSON.stringify(value))); });
        await page.goto(url);
        await page.waitForFunction(() => window.demo?.state === 'idle');
        assert.equal(await page.locator('footer').count(), 0, 'No hint footer');
        const appearance = await page.evaluate(() => ({
            fonts: [...document.fonts].map(font => ({family:font.family, weight:font.weight, status:font.status})),
            theme: demo.terminal.options.theme,
            features: getComputedStyle(document.querySelector('.xterm-rows')).fontFeatureSettings,
        }));
        assert.equal(appearance.fonts.filter(font => font.family.includes('FiraCode') && font.status === 'loaded').length, 2);
        assert.equal(appearance.theme.cursor, '#cb0000');
        assert.equal(appearance.theme.background, '#000000');
        assert.match(appearance.features, /"ss08"/);
        console.log('APPEARANCE', JSON.stringify(appearance));
        await page.selectOption('#terminal-theme', 'light');
        assert.equal(await page.evaluate(() => demo.terminal.options.theme.background), '#fafafa');
        assert.equal(await page.locator('#terminal').evaluate(node => getComputedStyle(node).backgroundColor), 'rgb(250, 250, 250)');
        await page.reload();
        await page.waitForFunction(() => window.demo?.state === 'idle');
        assert.equal(await page.locator('#terminal-theme').inputValue(), 'light');
        assert.equal(await page.evaluate(() => demo.terminal.options.theme.background), '#fafafa');
        await page.screenshot({path:`${output}/terminal-light-desktop.png`});
        await page.setViewportSize({width:430,height:720});
        await page.screenshot({path:`${output}/terminal-light-phone.png`});
        await page.selectOption('#terminal-theme', 'dark');
        await page.setViewportSize({width:1100,height:720});
        console.log('TERMINAL THEMES light/dark and reload persistence passed');
        await page.evaluate(() => new Promise(resolve => demo.terminal.write(
            '\x1b[?25l-> => == != === <= >=', resolve)));
        const ligatures = await page.locator('.xterm-screen').screenshot({path:`${output}/ligatures.png`});
        await page.locator('.xterm-rows').evaluate(rows => {
            rows.style.fontFeatureSettings = getComputedStyle(rows).fontFeatureSettings
                .replace('"calt"', '"calt" 0').replace('"liga"', '"liga" 0');
        });
        const separate = await page.locator('.xterm-screen').screenshot();
        assert.ok(!ligatures.equals(separate), 'Programming ligatures change the rendered operator glyphs');
        await page.locator('.xterm-rows').evaluate(rows => { rows.style.fontFeatureSettings = ''; });
        await page.evaluate(() => demo.terminal.reset());
        const focusWidth = process.argv.includes('--focus-phone') ? 54 : 100;
        await dimensions(page, focusWidth, 30);
        await page.evaluate(() => {
            demo.lastOutput = performance.now();
            const write = demo.terminal.write.bind(demo.terminal);
            demo.terminal.write = (...args) => { demo.lastOutput = performance.now(); return write(...args); };
        });
        await page.click('#start');
        if (process.argv.includes('--loading-reset')) {
            await reset(page);
            return;
        }
        if (process.argv.includes('--activation-only')) await page.evaluate(() => demo.terminal.focus());
        await waitText(page, probe ? 'PASS crossterm raw input' : 'Welcome to peregrine', 90000);
        if (!probe) {
            await page.waitForFunction(() => demo.screenReady === true);
            assert.equal(await page.evaluate(() => document.activeElement === demo.terminal.textarea), true,
                'The first parsed guest screen activates the terminal');
            assert.ok(await page.evaluate(() => demo.readyMs >= demo.spawnMs));
            assert.ok(await page.evaluate(() => demo.readyFrame > demo.activationFrame), 'Guest frame after activation');
        }
        await page.waitForFunction(() => performance.now() - demo.lastOutput > 100);
        if (!probe) {
            await page.evaluate(() => demo.terminal.blur());
            await page.waitForFunction(() => performance.now() - demo.lastOutput > 100);
            const before = await page.evaluate(snapshot);
            const cursorBefore = await page.evaluate(() => [demo.terminal.buffer.active.cursorX,
                demo.terminal.buffer.active.cursorY]);
            await page.evaluate(() => {
                demo.focusOutput = '';
                demo.focusBytes = 0;
                demo.focusFrames = 0;
                const write = demo.terminal.write.bind(demo.terminal);
                demo.terminal.write = (data, ...rest) => {
                    demo.focusOutput += typeof data === 'string' ? data : new TextDecoder().decode(data);
                    demo.focusBytes += typeof data === 'string' ? new TextEncoder().encode(data).length : data.length;
                    return write(data, ...rest);
                };
                demo.focusObserver = demo.terminal.parser.registerCsiHandler({prefix:'?', final:'l'}, params => {
                    if (params.includes(2026)) demo.focusFrames++;
                    return false;
                });
                demo.terminal.focus();
            });
            await page.waitForFunction(() => demo.focusFrames > 0);
            const after = await page.evaluate(snapshot);
            const cursorAfter = await page.evaluate(() => [demo.terminal.buffer.active.cursorX,
                demo.terminal.buffer.active.cursorY]);
            const focusOutput = await page.evaluate(() => demo.focusOutput);
            assert.equal(after.text, before.text, 'Focus retains the displayed cells');
            assert.deepEqual(cursorAfter, cursorBefore, 'Focus retains the cursor');
            if (!process.argv.includes('--focus-control')) {
                assert.ok(!focusOutput.includes('\x1b[2J'), 'Preserved focus does not clear the screen');
            }
            if (process.argv.includes('--focus-traffic')) {
                const moves = [...focusOutput.matchAll(/\x1b\[(\d+);(\d+)H/g)];
                // The last CUP restores the cursor after painting, if any.
                const rows = moves.length ? new Set(moves.slice(0, -1).map(match => match[1])).size : 0;
                const bytes = await page.evaluate(() => demo.focusBytes);
                console.log('FOCUS_TRAFFIC', JSON.stringify({rows, bytes, text:after.text, cursor:cursorAfter}));
            }
            await page.evaluate(() => demo.focusObserver.dispose());
        }
        if (process.argv.includes('--activation-only')) {
            await page.screenshot({path: `${output}/activation-${focusWidth}.png`});
            await reset(page);
            return;
        }
        if (process.argv.includes('--quit-only')) {
            await page.keyboard.type('q');
            await page.waitForFunction(() => demo.state === 'passed' || demo.state === 'failed', null, {timeout:10000});
            assert.equal(await page.evaluate(() => demo.state), 'passed');
            await reset(page);
            return;
        }
        if (process.argv.includes('--reset-only')) {
            await reset(page);
            return;
        }
        if (probe) {
            await page.keyboard.type('a');
            await page.keyboard.insertText('é');
            await page.keyboard.press('ArrowUp');
            await waitText(page, "Char('é')");
            await waitText(page, 'code: Up');
            await page.evaluate(() => demo.terminal.paste('pasted nebula'));
            await waitText(page, 'Paste("pasted nebula")');
            await page.mouse.click(120,300);
            await waitText(page, 'EVENT Mouse');
            const wide = await page.evaluate(() => ({cols:demo.terminal.cols, rows:demo.terminal.rows}));
            await page.screenshot({path: `${output}/desktop.png`});
            await dimensions(page, 54, 30);
            await page.waitForFunction(old => demo.terminal.cols !== old, wide.cols);
            const narrow = await page.evaluate(() => ({cols:demo.terminal.cols, rows:demo.terminal.rows}));
            await waitText(page, `SIZE ${narrow.cols} ${narrow.rows}`);
            await page.screenshot({path: `${output}/phone.png`});
            await page.keyboard.type('q');
            await page.waitForFunction(() => demo.state === 'passed' || demo.state === 'failed');
            const result = await page.evaluate(snapshot);
            console.log(JSON.stringify(result, null, 2));
            assert.equal(result.state, 'passed');
            assert.match(result.text, /PASS crossterm worker wake \d+ ms/);
            assert.match(result.text, /PASS allocation-free warm terminal wake/);
        } else {
            console.log('VIEWER', JSON.stringify(await page.evaluate(snapshot)));
            if (process.argv.includes('--themes-only')) {
                const configs = await page.evaluate(async () => {
                    const files = {};
                    for (const name of ['config.toml','faces.toml','faces.state.toml']) {
                        const result = await demo.sandbox.command('rg', ['--no-config','--no-mmap','--color=never','--no-line-number','^',
                            `/workspace/home/.config/peregrine/${name}`]).run({outputBytes:1024*1024, timeoutMs:20000});
                        files[name] = result.text();
                    }
                    return files;
                });
                assert.match(configs['faces.toml'], /\[themes\.nord-frost\]/);
                assert.match(configs['config.toml'], /\[editor\]/);
                assert.match(configs['faces.state.toml'], /overlays = \[\]/);
                const before = (await page.evaluate(snapshot)).text;
                await page.selectOption('#terminal-theme', 'light');
                assert.equal((await page.evaluate(snapshot)).text, before, 'Theme switching preserves terminal contents');
                await page.screenshot({path:`${output}/viewer-light-desktop.png`});
                await dimensions(page,54,30);
                await waitText(page, 'peregrine');
                await page.screenshot({path:`${output}/viewer-light-phone.png`});
                await page.selectOption('#terminal-theme', 'dark');
                await page.keyboard.press('Alt+x');
                await waitText(page,'M-x');
                await page.keyboard.type('load-theme');
                await page.keyboard.press('Enter');
                await waitText(page,'nord-frost');
                await page.keyboard.press('Control+g');
                console.log('CONFIG seeded files and custom theme picker passed');
                await reset(page);
                return;
            }
            if (process.argv.includes('--memory-only')) {
                await page.keyboard.type('gi');
                await waitText(page, 'Wasm linear memory');
                await page.screenshot({path: `${output}/wasm-memory.png`});
                await page.keyboard.type('m');
                // Allow two existing 500 ms collector idle intervals.
                await page.waitForTimeout(1250);
                await page.keyboard.press('Alt+x');
                await waitText(page, 'M-x');
                await page.keyboard.type('interaction-stats-dump');
                await page.keyboard.press('Enter');
                await waitText(page, 'Saved interaction statistics');
                const report = await page.evaluate(async () => {
                    const output = await demo.sandbox.command('rg', [
                        '--no-config', '--no-mmap', '--color=never', '--no-line-number', '^',
                        '/workspace/home/.local/state/peregrine/interaction-stats-1-1.json',
                    ]).run({outputBytes:16*1024*1024, timeoutMs:20000});
                    return JSON.parse(output.text());
                });
                assert.equal(report.schema_version, 2);
                assert.equal(report.memory.metric, 'wasm_linear_memory');
                assert.match(report.memory.source, /memory.size/);
                assert.ok(report.memory.latest_kib > 0);
                assert.equal(report.memory.latest_kib % 64, 0, 'Guest page count converted to KiB');
                assert.ok(report.memory.idle_samples.length > 0, 'Idle Wasm samples');
                assert.ok(report.recent_samples.some(sample => sample.memory_kib > 0), 'Per-record Wasm samples');
                console.log('MEMORY', JSON.stringify(report.memory));
                await page.keyboard.type('M');
                await page.keyboard.type('/Idle Wasm linear memory');
                await waitSearchMatches(page);
                await page.keyboard.press('Enter');
                await waitText(page, 'Idle Wasm linear memory');
                await page.screenshot({path: `${output}/wasm-memory-idle.png`});
                await page.keyboard.type('/when the collector processed this record');
                await waitSearchMatches(page);
                await page.keyboard.press('Enter');
                await waitText(page, 'Wasm linear memory');
                await page.screenshot({path: `${output}/wasm-memory-details.png`});
                await dimensions(page, 54, 30);
                await waitText(page, 'Wasm linear memory');
                await page.screenshot({path: `${output}/wasm-memory-phone.png`});
                await reset(page);
                return;
            }
            if (process.argv.includes('--stats-only')) {
                for (let sample=0; sample<12; sample++) {
                    await page.keyboard.press(sample % 2 ? 'ArrowUp' : 'ArrowDown');
                    await page.waitForTimeout(20);
                }
                await page.keyboard.type('gi');
                await waitText(page, '*interaction-stats*');
                await page.waitForFunction(() => Array.from({length:demo.terminal.buffer.active.length}, (_,i) =>
                    demo.terminal.buffer.active.getLine(i)?.translateToString(true)).join('\n').match(/min:[1-9]\d{0,2}µs/), null, {timeout:15000});
                console.log('STATS', JSON.stringify(await page.evaluate(snapshot)));
                await page.screenshot({path: `${output}/interaction-stats.png`});
                await reset(page);
                return;
            }
            if (process.argv.includes('--links-only')) {
                await clickText(page, 'Project notes');
                await waitText(page, 'peregrine lane');
                await page.keyboard.type('/AGENTS.md');
                await waitText(page, '1/2');
                await page.keyboard.press('Control+s');
                await waitText(page, '2/2');
                await page.keyboard.press('Enter');
                await page.waitForFunction(() => !Array.from({length:demo.terminal.rows}, (_,i) =>
                    demo.terminal.buffer.active.getLine(i)?.translateToString(true)).join('\n').includes('Isearch'));
                await page.keyboard.press('Enter');
                await waitText(page, 'peregrine agent guide');
                await page.screenshot({path: `${output}/revision-working-copy.png`});
                await reset(page);
                return;
            }
            await page.screenshot({path: `${output}/desktop.png`});
            const contextPrevented = await page.locator('#terminal').evaluate(host =>
                !host.dispatchEvent(new MouseEvent('contextmenu', {bubbles:true, cancelable:true, ctrlKey:true})));
            assert.ok(contextPrevented, 'Terminal owns Control-click context menu');
            await clickText(page, 'Markdown guide', ['Control']);
            await waitText(page, 'This is the same viewer');
            await waitText(page, 'welcome.org');
            await page.screenshot({path: `${output}/control-click.png`});
            await page.keyboard.press('Control+x');
            await page.keyboard.type('0');
            await waitText(page, 'Welcome to peregrine');
            // Exercise macOS's composed Option characters with physical key codes.
            for (const [key, code] of [['†', 'KeyT'], ['®', 'KeyR']]) {
                await page.locator('.xterm-helper-textarea').dispatchEvent('keydown', {key, code, altKey:true});
                await page.locator('.xterm-helper-textarea').dispatchEvent('keyup', {key, code, altKey:true});
                if (code === 'KeyT') {
                    await waitText(page, 'Go to heading');
                    await page.keyboard.type('Folding');
                    await waitText(page, 'Go to heading: Folding');
                    await page.screenshot({path: `${output}/meta-t.png`});
                    await page.keyboard.press('Control+g');
                } else {
                    await waitText(page, '(Fundamental)');
                    await page.screenshot({path: `${output}/meta-r.png`});
                    await page.locator('.xterm-helper-textarea').dispatchEvent('keydown', {key, code, altKey:true});
                    await page.locator('.xterm-helper-textarea').dispatchEvent('keyup', {key, code, altKey:true});
                    await waitText(page, '(Org)');
                }
            }
            await page.keyboard.press('Alt+x');
            await waitText(page, 'M-x');
            await page.keyboard.press('Control+g');
            await page.keyboard.press('Alt+z');
            await waitText(page, 'Zoxide:');
            await waitText(page, 'notes/');
            await page.screenshot({path: `${output}/zoxide.png`});
            if (process.argv.includes('--zoxide-only')) {
                await page.keyboard.type('notes/peregrine');
                await waitText(page, 'peregrine/');
                await page.keyboard.press('Enter');
                await waitText(page, '/workspace/notes/peregrine');
                await waitText(page, 'Search:');
                await page.screenshot({path: `${output}/zoxide-selected.png`});
                await dimensions(page, 54, 30);
                await waitText(page, 'Search:');
                await page.screenshot({path: `${output}/zoxide-phone.png`});
                await reset(page);
                return;
            }
            await page.keyboard.press('Control+g');
            await waitText(page, 'Welcome to peregrine');
            await clickText(page, 'Markdown guide');
            await waitText(page, 'This is the same viewer');
            await page.keyboard.type('b');
            await waitText(page, 'Welcome to peregrine');
            await clickText(page, 'Repository source');
            await waitText(page, 'mod cli;');
            await waitText(page, '(Rust)');
            await page.screenshot({path: `${output}/repository-source.png`});
            await page.keyboard.type('b');
            await waitText(page, 'Welcome to peregrine');
            await clickText(page, 'Project notes');
            await waitText(page, 'peregrine lane');
            await page.screenshot({path: `${output}/repository-notes.png`});
            await page.keyboard.type('b');
            await waitText(page, 'Welcome to peregrine');
            await page.keyboard.press('Shift+Tab');
            await waitText(page, 'OVERVIEW');
            await page.keyboard.type('/nebula');
            await waitText(page, '1/2');
            await page.keyboard.press('Enter');
            console.log('SEARCH', JSON.stringify(await page.evaluate(snapshot)));
            await page.keyboard.type('xf');
            await waitText(page, 'Search:');
            await page.keyboard.type('src/main.rs # mod cli');
            await waitText(page, '1 matches');
            await waitText(page, 'main.rs');
            await page.screenshot({path: `${output}/repository-search.png`});
            console.log('REPOSITORY SEARCH', JSON.stringify(await page.evaluate(snapshot)));
            if (process.argv.includes('--repository-only')) {
                await page.keyboard.press('Enter');
                await waitText(page, 'mod cli;');
                await waitText(page, '(Rust)');
                await dimensions(page, 54, 30);
                await waitText(page, 'mod cli;');
                await page.screenshot({path: `${output}/repository-phone.png`});
                await reset(page);
                return;
            }
            await page.keyboard.press('Control+u');
            await page.keyboard.type('sample.rs # missing-sentinel');
            await waitText(page, '0 matches');
            await page.keyboard.press('Control+u');
            await page.keyboard.type('sample.rs # nebula');
            await waitText(page, '1 matches');
            await waitText(page, 'sample.rs');
            await page.keyboard.press('Enter');
            await waitText(page, 'fn main');
            await waitText(page, '(Rust)');
            const colors = await page.evaluate(() => {
                const term = demo.terminal;
                const colors = new Set();
                for (let row=0;row<term.rows-2;row++) {
                    const line=term.buffer.active.getLine(row);
                    for (let col=0;col<term.cols;col++) {
                        const cell=line?.getCell(col);
                        if (cell?.getChars().trim()) colors.add(cell.getFgColor());
                    }
                }
                return colors.size;
            });
            assert.ok(colors >= 3, `Source highlighting colors: ${colors}`);
            await page.screenshot({path: `${output}/source.png`});
            await page.keyboard.press('Alt+Enter');
            await waitText(page, 'browser demo does not support');
            console.log('INTEGRATION', JSON.stringify(await page.evaluate(snapshot)));
            await dimensions(page, 54, 30);
            await page.waitForFunction(() => demo.terminal.cols < 60);
            await waitText(page, 'fn main');
            await page.screenshot({path: `${output}/phone.png`});
            console.log('NARROW', JSON.stringify(await page.evaluate(snapshot)));
            await reset(page);
        }
    } finally { await browser.close(); }
})().catch(error => { console.error(error); process.exitCode = 1; });
