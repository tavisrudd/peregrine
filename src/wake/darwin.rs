//! Apple Silicon's hardware wait and the macOS power-state read that gates it
//! (ADR 0002, window plan `decision-darwin-wait`).
//!
//! The wait parks the UI thread with `WFE` (or `WFET` where the CPU has
//! `FEAT_WFxT`) on an exclusive pair load of the doorbell. It holds the
//! performance cluster at its top clock, so it runs only outside Low Power
//! Mode, with a shorter activity window on battery; `pmset` answers that
//! once, on a worker, at startup.
//! The parsers are plain text and compile on every host for tests; only the
//! instructions are gated on Apple aarch64.

use std::time::Duration;

/// Where the Mac draws power from, as `pmset -g batt` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PowerSource {
    Mains,
    Battery,
}

/// The startup power answer. Outside Low Power Mode the hardware wait runs on
/// either source; the window length follows the source (`Instructions::window`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PowerState {
    pub(crate) source: PowerSource,
    pub(crate) low_power: bool,
}

impl PowerState {
    pub(crate) fn permits_hardware_wait(self) -> bool {
        !self.low_power
    }
}

const PMSET: &str = "/usr/bin/pmset";
const PMSET_LIMIT: Duration = Duration::from_secs(2);
const PMSET_BYTES: usize = 64 * 1024;

/// Read the power source and Low Power Mode once. Any failure, timeout or
/// unrecognized output is no answer, which keeps the kernel wait.
pub(crate) fn read_power_state(permit: &crate::worker::WorkerPermit) -> Option<PowerState> {
    let run = |arguments: &[&str]| {
        let output = permit
            .run(
                std::process::Command::new(PMSET).args(arguments),
                PMSET_LIMIT,
                PMSET_BYTES,
            )
            .ok()?;
        output
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let source = parse_source(&run(&["-g", "batt"])?)?;
    let low_power = parse_low_power(&run(&["-g"])?)?;
    Some(PowerState { source, low_power })
}

/// The first line of `pmset -g batt`: `Now drawing from 'AC Power'` or
/// `'Battery Power'`. Any other source (a UPS) is no answer.
pub(super) fn parse_source(text: &str) -> Option<PowerSource> {
    let rest = text
        .lines()
        .next()?
        .trim()
        .strip_prefix("Now drawing from '")?;
    match rest.split('\'').next()? {
        "AC Power" => Some(PowerSource::Mains),
        "Battery Power" => Some(PowerSource::Battery),
        _ => None,
    }
}

/// Low Power Mode in the settings `pmset -g` lists under `Currently in use:`:
/// `lowpowermode 1`, or `powermode 1` on releases that name it so (2 is High
/// Power Mode). A listing without either key has no Low Power Mode. Output
/// without that section is no answer.
pub(super) fn parse_low_power(text: &str) -> Option<bool> {
    let mut lines = text.lines();
    lines.find(|line| line.trim() == "Currently in use:")?;
    let mut low_power = false;
    for line in lines {
        let mut fields = line.split_whitespace();
        let (Some(key), Some(value)) = (fields.next(), fields.next()) else {
            continue;
        };
        if matches!(key, "lowpowermode" | "powermode") {
            low_power |= value.parse::<u32>().ok()? == 1;
        }
    }
    Some(low_power)
}

/// `hw.optional.arm.FEAT_WFxT` is 1 on cores with `WFET`; a missing key or
/// any other value means the `WFE` loop.
#[cfg(any(test, all(target_arch = "aarch64", target_vendor = "apple")))]
pub(super) fn wfxt_from_sysctl(value: Option<i32>) -> bool {
    value == Some(1)
}

#[cfg(all(target_arch = "aarch64", target_vendor = "apple"))]
pub(super) use hardware::{counter_frequency, wfxt, Wfe};

#[cfg(all(target_arch = "aarch64", target_vendor = "apple"))]
mod hardware {
    use super::super::{Doorbell, WaitBackend};
    use std::arch::asm;
    use std::sync::atomic::Ordering;

    /// `CNTFRQ_EL0`, the generic timer's tick rate (24 MHz on M-series).
    pub(in super::super) fn counter_frequency() -> u64 {
        let frequency: u64;
        // SAFETY: CNTFRQ_EL0 is readable at EL0 on every Apple aarch64 core.
        unsafe {
            asm!("mrs {f}, cntfrq_el0", f = out(reg) frequency, options(nomem, nostack, preserves_flags))
        };
        frequency
    }

    fn counter() -> u64 {
        let ticks: u64;
        // SAFETY: CNTVCT_EL0 is readable at EL0; ISB keeps the read in order.
        unsafe {
            asm!("isb", "mrs {t}, cntvct_el0", t = out(reg) ticks, options(nostack, preserves_flags))
        };
        ticks
    }

    /// Whether this core has `WFET`, read once at backend detection.
    pub(in super::super) fn wfxt() -> bool {
        let mut value: i32 = 0;
        let mut length = std::mem::size_of::<i32>();
        // SAFETY: the name is NUL-terminated and the output buffer is an i32
        // whose size is passed in `length`; no new value is written.
        let status = unsafe {
            libc::sysctlbyname(
                c"hw.optional.arm.FEAT_WFxT".as_ptr(),
                (&mut value as *mut i32).cast(),
                &mut length,
                std::ptr::null_mut(),
                0,
            )
        };
        super::wfxt_from_sysctl(
            (status == 0 && length == std::mem::size_of::<i32>()).then_some(value),
        )
    }

    /// One wait's backend. `arm` only snapshots the doorbell: on ARM the
    /// readiness predicate between `arm` and `sleep` may store, and a local
    /// store can clear the exclusive monitor without an event, so the
    /// monitor is set in `sleep`, after the predicate.
    pub(in super::super) struct Wfe {
        pub(in super::super) wfxt: bool,
        doorbell: *const Doorbell,
        tail: u64,
        word: u64,
    }

    impl Wfe {
        pub(in super::super) fn new(wfxt: bool) -> Self {
            Self {
                wfxt,
                doorbell: std::ptr::null(),
                tail: 0,
                word: 0,
            }
        }
    }

    impl WaitBackend for Wfe {
        fn arm(&mut self, doorbell: &Doorbell) {
            self.doorbell = doorbell;
            self.tail = doorbell.tail.load(Ordering::Acquire);
            self.word = doorbell.worker_bits.load(Ordering::Acquire);
        }
        /// The backend's one wait: until a doorbell word changes or `ticks`
        /// of the generic timer pass.
        fn sleep(&mut self, ticks: u32, _hint: u32) {
            debug_assert!(!self.doorbell.is_null(), "sleep follows arm");
            let deadline = counter().saturating_add(u64::from(ticks));
            if self.wfxt {
                wait::<true>(self.doorbell, self.tail, self.word, deadline);
            } else {
                wait::<false>(self.doorbell, self.tail, self.word, deadline);
            }
        }
    }

    /// Exclusive pair load of tail and worker word, then wait for an event:
    /// a store by another core to the doorbell clears the monitor and ends
    /// the wait; so does the event stream (about every 1.3 microseconds on
    /// M-series), after which the loop checks the deadline. `WFET` also ends
    /// at the deadline itself. The instruction is chosen per call, never per
    /// iteration.
    fn wait<const WFXT: bool>(doorbell: *const Doorbell, tail: u64, word: u64, deadline: u64) {
        loop {
            let (now_tail, now_word): (u64, u64);
            // SAFETY: `doorbell` points at the 128-byte-aligned doorbell that
            // `monitored_step` borrows across arm and sleep; tail and worker
            // word are its first 16 bytes, so the pair load is aligned.
            // No nomem: publication loads stay ordered around the wait.
            unsafe {
                asm!("ldaxp {t}, {w}, [{p}]", p = in(reg) doorbell,
                t = out(reg) now_tail, w = out(reg) now_word,
                options(nostack, preserves_flags));
            }
            if now_tail != tail || now_word != word {
                break;
            }
            if WFXT {
                // WFET x9 (0xd5031000 | Rt): the assembler rejects the
                // mnemonic without the wfxt target feature.
                // SAFETY: executed only when FEAT_WFxT was detected; it
                // traps on cores without it. x9 holds the absolute
                // CNTVCT_EL0 deadline.
                unsafe {
                    asm!(".inst 0xd5031009", in("x9") deadline,
                    options(nostack, preserves_flags));
                }
            } else {
                // SAFETY: WFE is a hint available at EL0 on every aarch64 core.
                unsafe { asm!("wfe", options(nostack, preserves_flags)) };
            }
            if counter() >= deadline {
                break;
            }
        }
        // Every exit follows an LDAXP: drop the exclusive monitor it opened.
        // SAFETY: CLREX only drops this core's exclusive monitor.
        unsafe { asm!("clrex", options(nomem, nostack, preserves_flags)) };
    }
}
