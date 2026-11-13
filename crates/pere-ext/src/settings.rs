//! The engine settings a compiled artifact depends on. The compiler and the
//! runtime build their Wasmtime configuration from the same value, and its
//! short text form names the cache directory.

/// Whether compiled code checks the epoch deadline: every loop back edge and
/// function entry carries a check in `Deadline`, none in `Free`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    Deadline,
    Free,
}

/// The code generator. Only Cranelift is linked; the spike that measured
/// Winch (C1107) advises against adding it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Compiler {
    Cranelift,
}

/// Whether the bytes are a component or a core module.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Component,
    Module,
}

/// Everything besides the Wasm bytes that decides the compiled artifact.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Settings {
    pub mode: Mode,
    pub compiler: Compiler,
    pub kind: Kind,
}

impl Settings {
    /// Every settings value this build knows: the cache directories it may
    /// use.
    pub const ALL: [Self; 4] = [
        Self::new(Mode::Deadline, Compiler::Cranelift, Kind::Component),
        Self::new(Mode::Deadline, Compiler::Cranelift, Kind::Module),
        Self::new(Mode::Free, Compiler::Cranelift, Kind::Component),
        Self::new(Mode::Free, Compiler::Cranelift, Kind::Module),
    ];

    pub const fn new(mode: Mode, compiler: Compiler, kind: Kind) -> Self {
        Self {
            mode,
            compiler,
            kind,
        }
    }

    /// The cache-path form, such as `deadline-cranelift-component`.
    pub fn encode(&self) -> &'static str {
        match (self.mode, self.compiler, self.kind) {
            (Mode::Deadline, Compiler::Cranelift, Kind::Component) => {
                "deadline-cranelift-component"
            }
            (Mode::Deadline, Compiler::Cranelift, Kind::Module) => "deadline-cranelift-module",
            (Mode::Free, Compiler::Cranelift, Kind::Component) => "free-cranelift-component",
            (Mode::Free, Compiler::Cranelift, Kind::Module) => "free-cranelift-module",
        }
    }

    pub fn decode(text: &str) -> Option<Self> {
        let mut parts = text.split('-');
        let mode = match parts.next()? {
            "deadline" => Mode::Deadline,
            "free" => Mode::Free,
            _ => return None,
        };
        let compiler = match parts.next()? {
            "cranelift" => Compiler::Cranelift,
            _ => return None,
        };
        let kind = match parts.next()? {
            "component" => Kind::Component,
            "module" => Kind::Module,
            _ => return None,
        };
        parts
            .next()
            .is_none()
            .then_some(Self::new(mode, compiler, kind))
    }

    /// The configuration that decides compiled code. The runtime engine
    /// (C1110) starts from this and adds only what does not change the code,
    /// such as the instance pool, so its artifacts load there.
    #[cfg(feature = "wasmtime")]
    pub fn config(&self) -> wasmtime::Config {
        let mut config = wasmtime::Config::new();
        config
            .wasm_component_model(true)
            .epoch_interruption(self.mode == Mode::Deadline);
        #[cfg(feature = "cranelift")]
        config.strategy(match self.compiler {
            Compiler::Cranelift => wasmtime::Strategy::Cranelift,
        });
        config
    }

    /// Whether guest code compiled with these settings can be stopped: only
    /// `Deadline` code checks the epoch, so only it may run on the viewer's
    /// runtime engine, where the epoch ticker is the one way to end a
    /// runaway call.
    pub fn interruptible(&self) -> bool {
        self.mode == Mode::Deadline
    }
}

#[cfg(test)]
mod tests;
