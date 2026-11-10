// Standalone wake-latency probe for C1142 (Apple Silicon only).
//
// Measures how long a parked thread takes to notice a publication from
// another thread, for three wait paths:
//   wfe    - ldaxr on the doorbell word + WFE loop (the C1139 design)
//   ulock  - os_sync_wait_on_address / os_sync_wake_by_address_any (macOS 14.4+)
//   socket - poll() on an AF_UNIX socketpair (peregrine's kernel path today)
// plus "wfe-aa", a second WFE arm used as the A/A null,
//   wfe-qos - the WFE loop with the thread's QoS lowered (--demote) while it
//             waits and restored before the wake is timed
//   wfet    - WFET with a 250 us slice deadline (only where FEAT_WFxT is 1)
//
// Build:  rustc (on the Mac) -O --edition 2021 darwin_wait_probe.rs
// Run:    ./darwin_wait_probe latency [--gap-us N] [--samples N] [--rounds N] [--qos default|interactive]
//         ./darwin_wait_probe idle wfe|wfe-qos|wfet|sleep SECONDS [utility|background]
//         (for powermetrics; the last argument is the class wfe-qos lowers to)

use std::arch::asm;
use std::ffi::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

extern "C" {
    fn pthread_set_qos_class_self_np(qos: u32, relpri: c_int) -> c_int;
    fn pthread_cpu_number_np(cpu: *mut usize) -> c_int;
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn socketpair(domain: c_int, ty: c_int, protocol: c_int, sv: *mut c_int) -> c_int;
    fn poll(fds: *mut PollFd, nfds: u32, timeout: c_int) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, n: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, n: usize) -> isize;
    fn sysctlbyname(
        name: *const c_char,
        oldp: *mut c_void,
        oldlenp: *mut usize,
        newp: *mut c_void,
        newlen: usize,
    ) -> c_int;
}

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: i16,
    revents: i16,
}

const QOS_DEFAULT: u32 = 0x15;
const QOS_INTERACTIVE: u32 = 0x21;
const QOS_UTILITY: u32 = 0x11;
const QOS_BACKGROUND: u32 = 0x09;
const CLOCK_THREAD_CPUTIME_ID: u32 = 16;
const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;

type WaitFn = unsafe extern "C" fn(*mut c_void, u64, usize, u32) -> c_int;
type WakeFn = unsafe extern "C" fn(*mut c_void, usize, u32) -> c_int;

#[inline(always)]
fn ticks() -> u64 {
    let t: u64;
    unsafe { asm!("isb", "mrs {t}, cntvct_el0", t = out(reg) t, options(nostack)) };
    t
}

fn tick_hz() -> u64 {
    let f: u64;
    unsafe { asm!("mrs {f}, cntfrq_el0", f = out(reg) f, options(nomem, nostack)) };
    f
}

fn cpu_number() -> usize {
    let mut c = usize::MAX;
    unsafe { pthread_cpu_number_np(&mut c) };
    c
}

/// WFET (FEAT_WFxT) until the event, the event stream or `deadline` ticks.
/// Encoded directly so older assemblers accept it; Rt is x0. Never run it
/// on a core without FEAT_WFxT: it is undefined there.
#[inline(always)]
fn wfet(deadline: u64) {
    unsafe { asm!(".inst 0xd5031000", in("x0") deadline, options(nomem, nostack)) };
}

fn has_wfxt() -> bool {
    sysctl_str("hw.optional.arm.FEAT_WFxT") == "1"
}

/// The WFET form of `wfe_wait`: each sleep is bounded by a 250 us slice.
#[inline(always)]
fn wfet_wait(word: &AtomicU32, seen: u32, slice_ticks: u64) {
    let p = word.as_ptr();
    loop {
        let v: u32;
        unsafe { asm!("ldaxr {v:w}, [{p}]", p = in(reg) p, v = out(reg) v, options(nostack)) };
        if v != seen {
            unsafe { asm!("clrex", options(nomem, nostack)) };
            return;
        }
        wfet(ticks() + slice_ticks);
    }
}

/// Parks until `word` differs from `seen`: exclusive load arms the monitor,
/// WFE sleeps until a store from another core clears it (or the event stream
/// ticks, about every 1.3 us), then recheck.
#[inline(always)]
fn wfe_wait(word: &AtomicU32, seen: u32) {
    let p = word.as_ptr();
    loop {
        let v: u32;
        unsafe { asm!("ldaxr {v:w}, [{p}]", p = in(reg) p, v = out(reg) v, options(nostack)) };
        if v != seen {
            unsafe { asm!("clrex", options(nomem, nostack)) };
            return;
        }
        unsafe { asm!("wfe", options(nomem, nostack)) };
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Path {
    Wfe,
    WfeAa,
    WfeQos,
    Wfet,
    Ulock,
    Socket,
}

impl Path {
    fn name(self) -> &'static str {
        match self {
            Path::Wfe => "wfe",
            Path::WfeAa => "wfe-aa",
            Path::WfeQos => "wfe-qos",
            Path::Wfet => "wfet",
            Path::Ulock => "ulock",
            Path::Socket => "socket",
        }
    }
}

struct Ulock {
    wait: WaitFn,
    wake: WakeFn,
}

fn ulock() -> Option<Ulock> {
    unsafe {
        let w = dlsym(RTLD_DEFAULT, c"os_sync_wait_on_address".as_ptr());
        let k = dlsym(RTLD_DEFAULT, c"os_sync_wake_by_address_any".as_ptr());
        if w.is_null() || k.is_null() {
            return None;
        }
        Some(Ulock {
            wait: std::mem::transmute::<*mut c_void, WaitFn>(w),
            wake: std::mem::transmute::<*mut c_void, WakeFn>(k),
        })
    }
}

struct Run {
    lat_us: Vec<f64>,
    rx_cpu_pct: f64,
    rx_cpus: Vec<usize>,
}

fn spin_until(target: u64) {
    while ticks() < target {
        std::hint::spin_loop();
    }
}

fn run(path: Path, gap_us: u64, samples: usize, qos: u32, demote: u32, hz: u64) -> Run {
    let word = Arc::new(AtomicU32::new(0));
    let ack = Arc::new(AtomicUsize::new(0));
    let mut sv = [0 as c_int; 2];
    if path == Path::Socket {
        assert_eq!(unsafe { socketpair(1, 1, 0, sv.as_mut_ptr()) }, 0, "socketpair");
    }
    let lock = if path == Path::Ulock { ulock() } else { None };
    let rx_fd = sv[1];
    let tx_fd = sv[0];

    let rword = word.clone();
    let rack = ack.clone();
    let rx = std::thread::spawn(move || {
        unsafe { pthread_set_qos_class_self_np(qos, 0) };
        let lock = if path == Path::Ulock { ulock() } else { None };
        let mut t1 = Vec::with_capacity(samples);
        let mut cpus = Vec::with_capacity(samples);
        let cpu0 = unsafe { clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) };
        let wall0 = ticks();
        for i in 0..samples as u32 {
            match path {
                Path::Wfe | Path::WfeAa => wfe_wait(&rword, i),
                Path::WfeQos => {
                    unsafe { pthread_set_qos_class_self_np(demote, 0) };
                    wfe_wait(&rword, i);
                    unsafe { pthread_set_qos_class_self_np(qos, 0) };
                }
                Path::Wfet => wfet_wait(&rword, i, hz / 4000),
                Path::Ulock => {
                    let l = lock.as_ref().unwrap();
                    while rword.load(Ordering::Acquire) == i {
                        unsafe { (l.wait)(rword.as_ptr() as *mut c_void, i as u64, 4, 0) };
                    }
                }
                Path::Socket => {
                    let mut p = PollFd { fd: rx_fd, events: 1, revents: 0 };
                    unsafe { poll(&mut p, 1, -1) };
                    let mut b = 0u8;
                    unsafe { read(rx_fd, &mut b as *mut u8 as *mut c_void, 1) };
                }
            }
            t1.push(ticks());
            cpus.push(cpu_number());
            rack.store(i as usize + 1, Ordering::Release);
        }
        let wall = (ticks() - wall0) as f64 / hz as f64 * 1e9;
        let cpu = (unsafe { clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) } - cpu0) as f64;
        (t1, cpus, 100.0 * cpu / wall)
    });

    unsafe { pthread_set_qos_class_self_np(qos, 0) };
    let gap_ticks = gap_us * hz / 1_000_000;
    let mut t0 = Vec::with_capacity(samples);
    // Let the receiver park before the first sample.
    std::thread::sleep(Duration::from_millis(20));
    for i in 0..samples {
        while ack.load(Ordering::Acquire) < i {
            std::hint::spin_loop();
        }
        let target = ticks() + gap_ticks;
        if gap_us > 300 {
            std::thread::sleep(Duration::from_micros(gap_us - 200));
        }
        spin_until(target);
        let t = ticks();
        word.store(i as u32 + 1, Ordering::Release);
        match path {
            Path::Ulock => unsafe {
                let l = lock.as_ref().unwrap();
                (l.wake)(word.as_ptr() as *mut c_void, 4, 0);
            },
            Path::Socket => unsafe {
                let b = 1u8;
                write(tx_fd, &b as *const u8 as *const c_void, 1);
            },
            _ => {}
        }
        t0.push(t);
    }
    let (t1, cpus, pct) = rx.join().unwrap();
    let lat_us = t0
        .iter()
        .zip(&t1)
        .map(|(a, b)| (*b as f64 - *a as f64) / hz as f64 * 1e6)
        .collect();
    Run { lat_us, rx_cpu_pct: pct, rx_cpus: cpus }
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

fn sysctl_str(name: &str) -> String {
    let n = std::ffi::CString::new(name).unwrap();
    let mut buf = [0u8; 256];
    let mut len = buf.len();
    let r = unsafe { sysctlbyname(n.as_ptr(), buf.as_mut_ptr() as *mut c_void, &mut len, std::ptr::null_mut(), 0) };
    if r != 0 {
        return "?".into();
    }
    if len == 4 || len == 8 {
        // Integer sysctl.
        let mut v = [0u8; 8];
        v[..len].copy_from_slice(&buf[..len]);
        return u64::from_le_bytes(v).to_string();
    }
    String::from_utf8_lossy(&buf[..len]).trim_end_matches('\0').to_string()
}

fn latency(args: &[String]) {
    let mut gap_us = 30_000u64;
    let mut samples = 300usize;
    let mut rounds = 3usize;
    let mut qos = QOS_DEFAULT;
    let mut demote = QOS_UTILITY;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--gap-us" => gap_us = it.next().unwrap().parse().unwrap(),
            "--samples" => samples = it.next().unwrap().parse().unwrap(),
            "--rounds" => rounds = it.next().unwrap().parse().unwrap(),
            "--qos" => {
                qos = match it.next().unwrap().as_str() {
                    "interactive" => QOS_INTERACTIVE,
                    _ => QOS_DEFAULT,
                }
            }
            "--demote" => demote = parse_demote(it.next().unwrap()),
            other => panic!("unknown argument {other}"),
        }
    }
    let hz = tick_hz();
    let mut paths = vec![Path::Wfe, Path::WfeAa, Path::WfeQos, Path::Socket];
    if has_wfxt() {
        paths.insert(1, Path::Wfet);
    } else {
        println!("# FEAT_WFxT absent; wfet skipped");
    }
    if ulock().is_some() {
        paths.insert(2, Path::Ulock);
    } else {
        println!("# os_sync_wait_on_address not available (needs macOS 14.4+); ulock skipped");
    }
    println!(
        "# model={} macos={} FEAT_WFxT={} tick_hz={} gap_us={} samples={} rounds={} qos={} demote={}",
        sysctl_str("hw.model"),
        sysctl_str("kern.osproductversion"),
        sysctl_str("hw.optional.arm.FEAT_WFxT"),
        hz,
        gap_us,
        samples,
        rounds,
        if qos == QOS_INTERACTIVE { "interactive" } else { "default" },
        if demote == QOS_BACKGROUND { "background" } else { "utility" }
    );
    println!("round path     p50_us   p99_us   max_us  rx_cpu%  rx_cpus");
    let mut p99s: Vec<(Path, Vec<f64>)> = paths.iter().map(|p| (*p, Vec::new())).collect();
    for r in 0..rounds {
        // Rotate the arm order each round.
        let mut order = paths.clone();
        order.rotate_left(r % paths.len());
        for path in order {
            let mut run = run(path, gap_us, samples, qos, demote, hz);
            run.lat_us.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let mut cpus = run.rx_cpus.clone();
            cpus.sort();
            cpus.dedup();
            let p99 = pct(&run.lat_us, 99.0);
            println!(
                "{:>5} {:<7} {:>8.2} {:>8.2} {:>8.2} {:>8.1}  {:?}",
                r,
                path.name(),
                pct(&run.lat_us, 50.0),
                p99,
                run.lat_us[run.lat_us.len() - 1],
                run.rx_cpu_pct,
                cpus
            );
            p99s.iter_mut().find(|(p, _)| *p == path).unwrap().1.push(p99);
        }
    }
    println!("# median of per-round p99 (us):");
    for (p, mut v) in p99s {
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!("#   {:<7} {:.2}", p.name(), v[v.len() / 2]);
    }
}

fn idle(args: &[String]) {
    let mode = args.first().map(String::as_str).unwrap_or("wfe");
    let secs: u64 = args.get(1).map(|s| s.parse().unwrap()).unwrap_or(30);
    let demote = args.get(2).map(|s| parse_demote(s)).unwrap_or(QOS_UTILITY);
    unsafe { pthread_set_qos_class_self_np(QOS_DEFAULT, 0) };
    if mode == "wfe-qos" {
        unsafe { pthread_set_qos_class_self_np(demote, 0) };
    }
    if mode == "wfet" && !has_wfxt() {
        eprintln!("FEAT_WFxT absent: wfet would trap");
        std::process::exit(2);
    }
    println!("# idle {mode} for {secs} s, pid {}", std::process::id());
    let word = AtomicU32::new(0);
    let hz = tick_hz();
    let end = ticks() + secs * hz;
    let mut loops = 0u64;
    match mode {
        "wfet" => {
            let p = word.as_ptr();
            let slice = hz / 4000;
            while ticks() < end {
                let v: u32;
                unsafe { asm!("ldaxr {v:w}, [{p}]", p = in(reg) p, v = out(reg) v, options(nostack)) };
                if v != 0 {
                    break;
                }
                wfet(ticks() + slice);
                loops += 1;
            }
        }
        "wfe" | "wfe-qos" => {
            // The production slice loop: WFE until the word changes or the
            // deadline passes; here nothing ever publishes.
            let p = word.as_ptr();
            while ticks() < end {
                let v: u32;
                unsafe { asm!("ldaxr {v:w}, [{p}]", p = in(reg) p, v = out(reg) v, options(nostack)) };
                if v != 0 {
                    break;
                }
                unsafe { asm!("wfe", options(nomem, nostack)) };
                loops += 1;
            }
        }
        _ => std::thread::sleep(Duration::from_secs(secs)),
    }
    println!("# done; wfe wakes per second: {:.0}", loops as f64 / secs as f64);
}

fn parse_demote(s: &str) -> u32 {
    match s {
        "background" => QOS_BACKGROUND,
        "utility" => QOS_UTILITY,
        other => panic!("--demote takes utility or background, not {other}"),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("latency") => latency(&args[1..]),
        Some("idle") => idle(&args[1..]),
        _ => {
            eprintln!("usage: darwin_wait_probe latency [--gap-us N] [--samples N] [--rounds N] [--qos default|interactive] [--demote utility|background]");
            eprintln!("       darwin_wait_probe idle wfe|wfe-qos|wfet|sleep SECONDS [utility|background]");
            std::process::exit(2);
        }
    }
}
