import {Wasmer} from "./vendor/wasmer/dist/index.js";

const status = document.getElementById("status");
const start = document.getElementById("start");
const reset = document.getElementById("reset");
status.textContent = "Loading FiraCode Nerd Font…";
await Promise.all([400, 700].map(weight => document.fonts.load(`${weight} 14px "FiraCode Nerd Font"`))).catch(error => {
    status.textContent = `Font loading failed: ${error.message}`;
    throw error;
});
status.textContent = "Ready";
start.disabled = false;
const terminalThemes = {
    dark: {
        foreground: "#fefefe", background: "#000000", cursor: "#cb0000", cursorAccent: "#ffffff",
        selectionBackground: "#44475a",
        black: "#000000", red: "#df372a", green: "#66df42", yellow: "#eeeb4d",
        blue: "#1434f0", magenta: "#ce4697", cyan: "#66dcd2", white: "#fefefe",
        brightBlack: "#555555", brightRed: "#ea4024", brightGreen: "#72f54a", brightYellow: "#fefb53",
        brightBlue: "#1331f4", brightMagenta: "#eb51f7", brightCyan: "#74f9fd", brightWhite: "#ffffff",
    },
    light: {
        foreground: "#202124", background: "#fafafa", cursor: "#cb0000", cursorAccent: "#ffffff",
        selectionBackground: "#cbd5e1",
        black: "#202124", red: "#a82020", green: "#276329", yellow: "#805b00",
        blue: "#1434b5", magenta: "#8b267d", cyan: "#00666b", white: "#dddddd",
        brightBlack: "#62666d", brightRed: "#bc2525", brightGreen: "#317535", brightYellow: "#906800",
        brightBlue: "#284bc4", brightMagenta: "#9c338d", brightCyan: "#00777d", brightWhite: "#ffffff",
    },
};
const themePicker = document.getElementById("terminal-theme");
let initialTheme = "dark";
try {
    if (localStorage.getItem("peregrine-terminal-theme") === "light") initialTheme = "light";
} catch { /* Theme switching also works when storage is unavailable. */ }
const terminal = new Terminal({fontSize: 14, fontFamily: '"FiraCode Nerd Font", monospace', macOptionIsMeta: true,
    cursorStyle: "block", cursorBlink: false, theme: terminalThemes[initialTheme],
    scrollback: 2000, convertEol: true});
function setTerminalTheme(name) {
    terminal.options.theme = terminalThemes[name];
    document.documentElement.dataset.terminalTheme = name;
    themePicker.value = name;
    try { localStorage.setItem("peregrine-terminal-theme", name); } catch { /* Optional persistence. */ }
}
setTerminalTheme(initialTheme);
themePicker.addEventListener("change", () => {
    setTerminalTheme(themePicker.value);
    terminal.focus();
});
const fit = new FitAddon.FitAddon();
terminal.loadAddon(fit);
const host = document.getElementById("terminal");
terminal.open(host);
// Keep modified clicks inside the terminal; xterm forwards the mouse modifier.
host.addEventListener("contextmenu", event => event.preventDefault());
host.addEventListener("click", event => {
    if (event.ctrlKey) event.preventDefault();
});
terminal.attachCustomKeyEventHandler(event => {
    if (event.altKey && !event.ctrlKey && !event.metaKey && /^Key[A-Z]$/.test(event.code)) {
        event.preventDefault();
        event.stopPropagation();
        // macOS reports Option-t as † and Option-r as ®. The physical
        // letter identifies the Meta binding before those text substitutions.
        if (event.type === "keydown") {
            const letter = event.code.slice(3);
            send(`\x1b${event.shiftKey ? letter : letter.toLowerCase()}`);
        }
        return false;
    }
    return true;
});
let process;
let sandbox;
let wasmer;
let writes = Promise.resolve();
let stopping = false;
let completed = false;
let mode = "probe";
let disposal;
const acquisition = new AbortController();
// The acceptance driver reads xterm's public buffer and observes this lifecycle.
window.demo = {terminal, state: "idle", screenReady: false};
let screenFrames = 0;
let activationFrame;
// The presenter closes each synchronized frame with DECRST 2026. Observe it
// without consuming it, then activate only after xterm has parsed that write.
const readinessParser = terminal.parser.registerCsiHandler({prefix: "?", final: "l"}, params => {
    if (params.includes(2026)) screenFrames += 1;
    return false;
});
function activateScreen() {
    if (mode !== "viewer" || screenFrames === 0 || window.demo.screenReady || stopping) return;
    if (activationFrame === undefined) {
        activationFrame = screenFrames;
        window.demo.activationFrame = activationFrame;
        fit.fit();
        send(`\x1b[48;${terminal.rows};${terminal.cols};0;0t`);
        const alreadyFocused = terminal.hasFocus;
        terminal.focus();
        // A user may have focused the terminal while the guest was loading,
        // before it enabled reporting. Ensure that case gets the same exchange.
        if (alreadyFocused) send("\x1b[I");
        status.textContent = "Activating terminal…";
        return;
    }
    if (screenFrames <= activationFrame) return;
    readinessParser.dispose();
    window.demo.screenReady = true;
    window.demo.readyFrame = screenFrames;
    window.demo.readyMs = performance.now() - window.demo.startedAt;
    status.textContent = "Ready; click the terminal to explore";
}

const manifestReady = fetch("./manifest.json").then(async (response) => {
    if (!response.ok) throw new Error(`manifest.json: HTTP ${response.status}`);
    const manifest = await response.json();
    mode = manifest.mode;
    if (mode === "viewer") {
        document.title = "Try peregrine";
        document.querySelector("h1").textContent = "peregrine";
        start.textContent = "Start peregrine";
    }
    return manifest;
});
manifestReady.catch(fail);

new ResizeObserver(() => {
    fit.fit();
    if (window.demo.state === "running") {
        try {
            // The pinned runtime terminates this libc build on resizeTerminal.
            // The guest adopts dimensions from the standard in-band report.
            send(`\x1b[48;${terminal.rows};${terminal.cols};0;0t`);
        }
        catch (error) { fail(error); }
    }
}).observe(document.getElementById("terminal"));
terminal.onData((data) => {
    // The pinned WASIX TTY normalizes CR to LF even in raw mode. Encode
    // Enter explicitly so it stays distinct from C-j in the shared decoder.
    if (data === "\r") data = "\x1b[13u";
    else if (data === "\x1b\r") data = "\x1b[13;3u";
    send(data);
});

function send(data) {
    if (window.demo.state !== "running" || !process?.stdin) return;
    const input = process.stdin;
    writes = writes.then(() => input.write(data)).catch((error) => {
        if (!stopping && !completed) fail(error);
    });
}

function fail(error) {
    status.textContent = error.message ?? String(error);
    window.demo.state = "failed";
    terminal.writeln(`\r\nFAILED: ${status.textContent}`);
    console.error(error);
    void dispose().catch(console.error);
}

async function pipe(stream) {
    if (!stream) return;
    for await (const bytes of stream) terminal.write(bytes, window.demo.screenReady || mode !== "viewer" ? undefined : activateScreen);
}

start.onclick = async () => {
    if (!crossOriginIsolated || typeof SharedArrayBuffer === "undefined") {
        fail(new Error("Serve on HTTPS or localhost with COOP and COEP headers; see README."));
        return;
    }
    start.disabled = true;
    reset.disabled = false;
    window.demo.state = "loading";
    const started = performance.now();
    window.demo.startedAt = started;
    try {
        status.textContent = "Loading Wasm runtime and ripgrep…";
        wasmer = new Wasmer({parallelism: 2});
        const manifest = await manifestReady;
        mode = manifest.mode;
        if (stopping) throw new Error("Stopped");
        const response = await fetch(`./${manifest.module}`, {signal: acquisition.signal});
        if (!response.ok) throw new Error(`${manifest.module}: HTTP ${response.status}`);
        const module = new Uint8Array(await response.arrayBuffer());
        if (stopping) throw new Error("Stopped");
        const command = mode === "probe" ? "probe" : "pere";
        window.demo.stage = "creating application package";
        const application = await wasmer.packages.create({
            modules: {application: module},
            commands: {[command]: {module: "application"}},
        });
        if (stopping) throw new Error("Stopped");
        const files = mode === "viewer" ? await (await fetch("./examples.json", {signal: acquisition.signal})).json() : {};
        window.demo.stage = "creating sandbox";
        sandbox = await wasmer.sandboxes.create({
            packages: [application, "wasmer/ripgrep@=15.2.1"],
            files,
            env: {
                HOME: "/workspace/home",
                XDG_CONFIG_HOME: "/workspace/home/.config",
                XDG_STATE_HOME: "/workspace/home/.local/state",
                TERM: "xterm-256color",
                COLORTERM: "truecolor",
                PERE_TERMINAL_FOCUS_PRESERVATION: "in-page",
            },
            network: {mode: "disabled"},
            signal: acquisition.signal,
        });
        if (stopping) throw new Error("Stopped");
        window.demo.fs = sandbox.fs;
        window.demo.sandbox = sandbox;
        window.demo.stage = "spawning command";
        process = await sandbox.command(command, mode === "probe" ? ["--interactive"] : ["/workspace/welcome.org"], {cwd: "/workspace"}).spawn({
            terminal: {columns: terminal.cols, rows: terminal.rows},
            ...(mode === "probe" ? {timeoutMs: 120000} : {}),
        });
        if (stopping) {
            await killProcess(process);
            throw new Error("Stopped");
        }
        window.demo.state = "running";
        window.demo.spawnMs = performance.now() - started;
        status.textContent = mode === "probe" ? "Running; press keys, resize, then q" : "Drawing first screen…";
        if (mode === "probe") terminal.focus();
        const output = await Promise.all([process.wait(), pipe(process.stdout), pipe(process.stderr)]);
        completed = true;
        window.demo.exitCode = output[0].exitCode;
        if (window.demo.state !== "failed") {
            window.demo.state = stopping ? "stopped" : output[0].ok ? "passed" : "failed";
        }
        status.textContent = `${mode === "probe" ? "Probe" : "Demo"} ${window.demo.state}; reload to reset`;
    } catch (error) {
        if (stopping && window.demo.state !== "failed") {
            window.demo.state = "stopped";
            status.textContent = "Stopped; reload to reset";
        } else if (window.demo.state !== "failed") fail(error);
    } finally {
        await dispose();
    }
};

// The SDK can surface a runtime trap as an uncaught page error while its
// spawn promise is still pending. Close that runtime instead of leaving Loading.
window.addEventListener("error", (event) => {
    if (["loading", "running"].includes(window.demo.state)) {
        fail(event.error ?? new Error(event.message));
    }
});

function dispose() {
    if (disposal) return disposal;
    stopping = true;
    const running = process;
    process = undefined;
    disposal = (async () => {
        const errors = [];
        try { if (!completed) await killProcess(running); } catch (error) { errors.push(error); }
        window.demo.cleanupStage = "sandbox";
        try { await sandbox?.close(); } catch (error) { errors.push(error); }
        window.demo.cleanupStage = "runtime";
        try { await wasmer?.close(); } catch (error) { errors.push(error); }
        window.demo.cleanupStage = "done";
        if (errors.length) {
            const error = new AggregateError(errors, "Runtime cleanup failed");
            status.textContent = error.message;
            window.demo.state = "failed";
            console.error(error);
        }
    })();
    return disposal;
}

async function killProcess(running) {
    if (!running) return;
    window.demo.cleanupStage = "kill";
    await running.kill();
    // WASIX delivers signals after blocked poll returns. Closing stdin wakes
    // that poll, allowing forced termination to complete without another key.
    window.demo.cleanupStage = "wake input";
    try { await running.stdin?.write("\x1b[0n"); } catch { /* The process may already have exited. */ }
    window.demo.cleanupStage = "close input";
    try { await running.stdin?.close(); } catch { /* An exited process needs no wake. */ }
}

// The SDK cannot finish shutdown while peregrine's persistent worker threads
// are parked. The document owns this demo's lifetime; navigation terminates
// its dedicated workers and discards the sandbox filesystem together.
reset.onclick = () => {
    stopping = true;
    acquisition.abort();
    location.reload();
};
