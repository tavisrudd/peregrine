const {test} = require('node:test');
const assert = require('node:assert/strict');
const {readFileSync} = require('node:fs');
const adapter = import(`data:text/javascript;base64,${readFileSync(`${__dirname}/clock.js`).toString('base64')}`);
const guest = new WebAssembly.Module(Uint8Array.from([0, 97, 115, 109, 1, 0, 0, 0, 1, 8, 1, 96, 3, 127, 126, 127, 1, 127, 2, 56, 2, 22, 119, 97, 115, 105, 95, 115, 110, 97, 112, 115, 104, 111, 116, 95, 112, 114, 101, 118, 105, 101, 119, 49, 14, 99, 108, 111, 99, 107, 95, 116, 105, 109, 101, 95, 103, 101, 116, 0, 0, 3, 101, 110, 118, 6, 109, 101, 109, 111, 114, 121, 2, 1, 1, 2]));

async function fixture(run) {
    const {withMonotonicClock} = await adapter;
    const saved = Object.getOwnPropertyDescriptor(globalThis, 'performance');
    const clock = {timeOrigin: 1000.25, tick: 0.125, now() { return this.tick; }};
    Object.defineProperty(globalThis, 'performance', {configurable:true, value:clock});
    const memory = new WebAssembly.Memory({initial:1, maximum:2});
    const calls = [];
    let status = 0;
    const imports = {env:{memory}, wasi_snapshot_preview1:{clock_time_get(id, precision, pointer) {
        calls.push([id, precision, pointer]);
        new DataView(memory.buffer).setBigUint64(pointer, 42n, true);
        return status;
    }}};
    try {
        const adapted = withMonotonicClock(guest, imports);
        await run({clock, memory, calls, imports, adapted, withMonotonicClock,
            setStatus(value) { status = value; },
            query(id=1) { return adapted.wasi_snapshot_preview1.clock_time_get(id, 1n, 8); },
            value() { return new DataView(memory.buffer).getBigUint64(8, true); }});
    } finally { Object.defineProperty(globalThis, 'performance', saved); }
}

test('monotonic timestamps retain real submillisecond deltas', () => fixture(f => {
    assert.equal(f.query(), 0);
    assert.equal(f.value(), 1000375000n);
    f.clock.tick += 0.005;
    f.query();
    assert.equal(f.value(), 1000380000n);
    assert.deepEqual(f.calls, [[1, 1n, 8], [1, 1n, 8]]);
    assert.notEqual(f.adapted, f.imports);
}));

test('realtime and syscall errors retain the runtime result', () => fixture(f => {
    f.query(0);
    assert.equal(f.value(), 42n);
    f.setStatus(21);
    assert.equal(f.query(), 21);
    assert.equal(f.value(), 42n);
}));

test('memory growth refreshes the timestamp destination', () => fixture(f => {
    f.query();
    f.memory.grow(1);
    f.clock.tick = 0.25;
    f.query();
    assert.equal(f.value(), 1000500000n);
}));

test('worker time origins describe the same shared epoch', () => fixture(f => {
    f.query();
    const first = f.value();
    f.clock.timeOrigin = 1000.125;
    f.clock.tick = 0.25;
    f.withMonotonicClock(guest, f.imports).wasi_snapshot_preview1.clock_time_get(1, 1n, 8);
    assert.equal(f.value(), first);
}));

test('modules without an accessible memory are unchanged', () => fixture(f => {
    const imports = {wasi_snapshot_preview1:f.imports.wasi_snapshot_preview1};
    assert.equal(f.withMonotonicClock(guest, imports), imports);
}));
