//! Exercise the browser platform before admitting changes to the shared viewer.

#[cfg(feature = "terminal-backend")]
mod allocations;

use std::{
    fs,
    io::{self, Write},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[cfg(not(feature = "terminal-backend"))]
use std::{
    io::Read,
    mem::MaybeUninit,
    sync::atomic::{AtomicBool, Ordering},
};

#[cfg(not(feature = "terminal-backend"))]
static WOKE: AtomicBool = AtomicBool::new(false);

#[cfg(not(feature = "terminal-backend"))]
extern "C" fn wake_handler(_signal: libc::c_int) {
    WOKE.store(true, Ordering::Relaxed);
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut previous = Instant::now();
    let mut minimum = Duration::MAX;
    let mut submillisecond = 0;
    for _ in 0..2000 {
        let now = Instant::now();
        let delta = now.duration_since(previous);
        if !delta.is_zero() {
            minimum = minimum.min(delta);
            submillisecond += usize::from(delta < Duration::from_millis(1));
        }
        previous = now;
    }
    println!(
        "CLOCK minimum {} ns; {submillisecond} submillisecond samples",
        minimum.as_nanos()
    );
    assert!(
        submillisecond > 0,
        "guest clock is quantized to milliseconds"
    );
    let started = Instant::now();
    fs::write("/workspace/probe.txt", "needle one\nother\nneedle two\n")?;
    assert_eq!(thread::spawn(|| 6 * 7).join().unwrap(), 42);
    println!("PASS threads and filesystem");

    let result = Command::new("rg")
        .args(["--no-config", "--count", "needle", "/workspace/probe.txt"])
        .output()?;
    if !result.status.success() {
        return Err(format!("rg failed: {}", String::from_utf8_lossy(&result.stderr)).into());
    }
    assert_eq!(String::from_utf8(result.stdout)?.trim(), "2");
    println!("PASS real rg subprocess and captured pipes");

    let mut child = Command::new("rg")
        .args(["--no-config", "needle"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    thread::sleep(Duration::from_millis(20));
    assert!(child.try_wait()?.is_none(), "rg must be waiting for input");
    child.kill()?;
    assert!(!child.wait()?.success());
    println!("PASS child cancellation and reaping");
    println!("PROBE READY {} ms", started.elapsed().as_millis());

    if std::env::args().any(|arg| arg == "--interactive") {
        interactive()?;
    }
    Ok(())
}

#[cfg(not(feature = "terminal-backend"))]
struct RawTerminal(libc::termios);

#[cfg(not(feature = "terminal-backend"))]
impl RawTerminal {
    fn enter() -> io::Result<Self> {
        let mut saved = MaybeUninit::<libc::termios>::uninit();
        // SAFETY: tcgetattr initializes the termios record on success, and fd 0
        // is the terminal attached by the browser runtime.
        if unsafe { libc::tcgetattr(0, saved.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the successful tcgetattr call initialized the whole record.
        let saved = unsafe { saved.assume_init() };
        let mut raw = saved;
        raw.c_lflag &= !(libc::ICANON | libc::ECHO);
        raw.c_cc[libc::VMIN] = 1;
        raw.c_cc[libc::VTIME] = 0;
        // SAFETY: raw is an initialized termios record that lives through the call.
        if unsafe { libc::tcsetattr(0, libc::TCSANOW, &raw) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(saved))
    }
}

#[cfg(not(feature = "terminal-backend"))]
impl Drop for RawTerminal {
    fn drop(&mut self) {
        let _ = io::stdout().write_all(b"\x1b[?1000l\x1b[?1006l");
        // SAFETY: restore the initialized record obtained from this terminal.
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &self.0) };
    }
}

#[cfg(not(feature = "terminal-backend"))]
fn interactive() -> io::Result<()> {
    let _raw = RawTerminal::enter()?;
    // SAFETY: zeroed signal records are initialized below before registration.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = wake_handler as *const () as libc::sighandler_t;
    // SAFETY: action lives through registration; the handler has the C ABI and
    // performs only an atomic store. The probe owns its process signal state.
    if unsafe { libc::sigemptyset(&mut action.sa_mask) } != 0
        || unsafe { libc::sigaction(libc::SIGWINCH, &action, std::ptr::null_mut()) } != 0
    {
        return Err(io::Error::last_os_error());
    }
    let wake_started = Instant::now();
    // SAFETY: getpid has no memory-safety preconditions.
    let pid = unsafe { libc::getpid() };
    let wake = thread::spawn(move || {
        thread::sleep(Duration::from_millis(20));
        // SAFETY: this is the probe's own process, with its handler registered.
        unsafe { libc::kill(pid, libc::SIGWINCH) }
    });
    let mut descriptor = libc::pollfd {
        fd: 0,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: descriptor is a valid single-element pollfd array.
    let polled = unsafe { libc::poll(&mut descriptor, 1, 2000) };
    assert_eq!(wake.join().unwrap(), 0);
    assert!(
        WOKE.swap(false, Ordering::Relaxed),
        "worker signal was lost"
    );
    println!(
        "WAKE {} ms poll={polled}",
        wake_started.elapsed().as_millis()
    );
    print!("\x1b[?1000h\x1b[?1006h");
    println!("PASS terminal raw input; press keys, q exits");
    let mut input = io::stdin();
    let mut byte = [0];
    let mut previous_size = (0, 0);
    loop {
        let mut state = MaybeUninit::<wasix::Tty>::uninit();
        // SAFETY: tty_get initializes state on success; the record is not read
        // when the runtime rejects the operation.
        unsafe {
            wasix::tty_get(state.as_mut_ptr())
                .map_err(|error| io::Error::other(error.to_string()))?;
            let state = state.assume_init();
            if (state.cols, state.rows) != previous_size {
                previous_size = (state.cols, state.rows);
                println!("SIZE {} {}", state.cols, state.rows);
                io::stdout().flush()?;
            }
        }
        let mut descriptor = libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: descriptor is a valid single-element pollfd array.
        let ready = unsafe { libc::poll(&mut descriptor, 1, 250) };
        if WOKE.swap(false, Ordering::Relaxed) {
            println!("SIGNAL SIGWINCH");
            io::stdout().flush()?;
        }
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if ready == 0 {
            continue;
        }
        input.read_exact(&mut byte)?;
        if byte[0] == b'q' {
            break;
        }
        println!("KEY {}", byte[0]);
        io::stdout().flush()?;
    }
    println!("PASS terminal polling and single-key delivery");
    Ok(())
}

#[cfg(feature = "terminal-backend")]
fn interactive() -> io::Result<()> {
    use crossterm::{
        event::{
            self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste,
            EnableMouseCapture, Event, KeyCode,
        },
        execute, terminal,
    };
    struct TerminalGuard;
    impl Drop for TerminalGuard {
        fn drop(&mut self) {
            let _ = execute!(io::stdout(), DisableBracketedPaste, DisableMouseCapture);
            let _ = terminal::disable_raw_mode();
        }
    }
    terminal::enable_raw_mode()?;
    let _guard = TerminalGuard;
    execute!(io::stdout(), EnableMouseCapture, EnableBracketedPaste)?;
    // Drain any startup size report before isolating the worker wake.
    while event::poll(Duration::ZERO)? {
        let _ = event::read()?;
    }
    let started = Instant::now();
    let wake = thread::spawn(|| {
        thread::sleep(Duration::from_millis(20));
        event::wake()
    });
    assert!(
        event::poll(Duration::from_secs(2))?,
        "worker wake did not make input ready"
    );
    let observed = event::read()?;
    wake.join().unwrap()?;
    assert!(
        matches!(observed, Event::Resize(_, _)),
        "worker wake must be a resize envelope"
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "worker wake waited for poll timeout"
    );
    writeln!(
        io::stdout(),
        "PASS crossterm worker wake {} ms\r",
        started.elapsed().as_millis()
    )?;
    // Initialization and worker joining are outside the observed warm loop.
    let allocations = allocations::count(|| {
        for _ in 0..64 {
            event::wake().unwrap();
            assert!(event::poll(Duration::ZERO).unwrap());
            assert!(matches!(event::read().unwrap(), Event::Resize(_, _)));
        }
    });
    assert_eq!(allocations, 0, "warm terminal wake round trips allocate");
    writeln!(io::stdout(), "PASS allocation-free warm terminal wake\r")?;
    let (cols, rows) = terminal::size()?;
    writeln!(io::stdout(), "SIZE {cols} {rows}\r")?;
    writeln!(
        io::stdout(),
        "PASS crossterm raw input; press keys, q exits\r"
    )?;
    io::stdout().flush()?;
    loop {
        if !event::poll(Duration::from_secs(60))? {
            continue;
        }
        let observed = event::read()?;
        if let Event::Resize(cols, rows) = observed {
            writeln!(io::stdout(), "SIZE {cols} {rows}\r")?;
        } else {
            writeln!(io::stdout(), "EVENT {observed:?}\r")?;
        }
        io::stdout().flush()?;
        if matches!(observed, Event::Key(event) if event.code == KeyCode::Char('q')) {
            break;
        }
    }
    writeln!(io::stdout(), "PASS crossterm polling and event delivery\r")?;
    Ok(())
}
