// Adapt the pinned runtime's guest monotonic clock without changing wall time.
// Every worker uses its timeOrigin, so timestamps share one epoch across threads.
export function withMonotonicClock(module, imports) {
    const descriptors = WebAssembly.Module.imports(module);
    const memoryImport = descriptors.find(item => item.kind === "memory");
    const clocks = descriptors.filter(item => item.kind === "function" && item.name === "clock_time_get");
    if (!memoryImport || clocks.length === 0) return imports;
    const memory = imports[memoryImport.module]?.[memoryImport.name];
    if (!(memory instanceof WebAssembly.Memory)) return imports;
    let view = new DataView(memory.buffer);
    const epoch = BigInt(Math.trunc(performance.timeOrigin)) * 1000000n;
    const fraction = performance.timeOrigin % 1;
    const adapted = {...imports};
    for (const clock of clocks) {
        const namespace = imports[clock.module];
        const original = namespace[clock.name];
        adapted[clock.module] = {...namespace, [clock.name](id, precision, pointer) {
            // Preserve runtime pending operations, errors and asyncify handling.
            const result = original(id, precision, pointer);
            if (id === 1 && result === 0) {
                if (view.buffer !== memory.buffer) view = new DataView(memory.buffer);
                const elapsed = BigInt(Math.round((fraction + performance.now()) * 1000000));
                view.setBigUint64(pointer >>> 0, epoch + elapsed, true);
            }
            return result;
        }};
    }
    return adapted;
}
