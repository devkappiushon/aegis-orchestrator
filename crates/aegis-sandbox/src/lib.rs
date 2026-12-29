//! Wasmtime tool sandbox with a fuel limit and a memory cap per call.
//!
//! Each call creates a fresh store and a fresh instance. A call cannot change
//! the state or the limits of the next call. A module that burns its fuel or
//! grows memory past the cap stops and returns a clear error.
//!
//! The crate also integrates with the run state machine through
//! [`SandboxStepExecutor`], which implements [`aegis_core::StepExecutor`].

mod executor;

use std::error::Error;
use std::fmt;

use wasmtime::{Config, Engine, Instance, Module, ResourceLimiter, Store, Trap, Val, ValType};

pub use executor::{SandboxStepExecutor, ToolStep};

/// Default fuel limit for one tool call.
pub const DEFAULT_FUEL: u64 = 1_000_000;

/// Default linear memory cap for one tool call, in bytes: 16 MiB.
pub const DEFAULT_MEMORY_BYTES: usize = 16 * 1024 * 1024;

/// Limits for one tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SandboxLimits {
    /// Maximum fuel units the call may burn. The call stops when fuel reaches 0.
    pub fuel: u64,
    /// Maximum size of a linear memory in bytes. A growth request past this
    /// cap is refused and the call returns a memory error.
    pub memory_bytes: usize,
}

impl Default for SandboxLimits {
    fn default() -> Self {
        Self {
            fuel: DEFAULT_FUEL,
            memory_bytes: DEFAULT_MEMORY_BYTES,
        }
    }
}

/// Errors from the tool sandbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxError {
    /// The wasm text or bytes are not a valid module.
    BadModule(String),
    /// The module could not be instantiated, for example due to a missing import.
    InstantiationFailed(String),
    /// The module has no export with this name.
    UnknownExport(String),
    /// The export has a different signature than the call expects.
    InvalidSignature {
        /// Name of the export.
        export: String,
        /// Signature the call expects.
        expected: String,
    },
    /// The call used all of its fuel.
    FuelExhausted {
        /// Fuel limit of the call.
        limit: u64,
    },
    /// The call tried to grow linear memory past the cap.
    MemoryLimitExceeded {
        /// Memory cap of the call, in bytes.
        limit_bytes: usize,
    },
    /// The call stopped with a wasm trap, such as `unreachable`.
    Trap(String),
    /// The wasmtime engine could not be configured or set up.
    Engine(String),
}

impl fmt::Display for SandboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadModule(message) => write!(f, "bad wasm module: {message}"),
            Self::InstantiationFailed(message) => {
                write!(f, "wasm instantiation failed: {message}")
            }
            Self::UnknownExport(name) => write!(f, "unknown export: {name}"),
            Self::InvalidSignature { export, expected } => {
                write!(
                    f,
                    "export {export} has the wrong signature: expected {expected}"
                )
            }
            Self::FuelExhausted { limit } => {
                write!(f, "fuel exhausted: call used the limit of {limit} units")
            }
            Self::MemoryLimitExceeded { limit_bytes } => {
                write!(
                    f,
                    "memory limit exceeded: call tried to grow past the cap of {limit_bytes} bytes"
                )
            }
            Self::Trap(message) => write!(f, "wasm trap: {message}"),
            Self::Engine(message) => write!(f, "wasm engine error: {message}"),
        }
    }
}

impl Error for SandboxError {}

/// A wasmtime engine configured with fuel metering.
///
/// The engine is reused for every tool. Each call gets its own store, so
/// calls do not share fuel or memory.
pub struct ToolSandbox {
    engine: Engine,
}

impl ToolSandbox {
    /// Create a sandbox engine with fuel metering turned on.
    pub fn new() -> Result<Self, SandboxError> {
        let mut config = Config::new();
        config.consume_fuel(true);
        let engine = Engine::new(&config).map_err(|err| SandboxError::Engine(err.to_string()))?;
        Ok(Self { engine })
    }

    /// Compile a wasm module from WAT text.
    ///
    /// `limits` become the default limits for calls to this tool. A call can
    /// override them with [`WasmTool::call_i32_with_limits`].
    pub fn load_wat(&self, wat: &str, limits: SandboxLimits) -> Result<WasmTool, SandboxError> {
        self.load(wat.as_bytes(), limits)
    }

    /// Compile a wasm module from binary wasm bytes.
    pub fn load_wasm(&self, bytes: &[u8], limits: SandboxLimits) -> Result<WasmTool, SandboxError> {
        self.load(bytes, limits)
    }

    fn load(&self, bytes: &[u8], limits: SandboxLimits) -> Result<WasmTool, SandboxError> {
        let module = Module::new(&self.engine, bytes)
            .map_err(|err| SandboxError::BadModule(err.to_string()))?;
        Ok(WasmTool {
            engine: self.engine.clone(),
            module,
            default_limits: limits,
        })
    }
}

/// One compiled wasm tool. Calls are independent and use a fresh store each time.
#[derive(Clone, Debug)]
pub struct WasmTool {
    engine: Engine,
    module: Module,
    default_limits: SandboxLimits,
}

impl WasmTool {
    /// Default limits used by [`WasmTool::call_i32`].
    pub fn default_limits(&self) -> SandboxLimits {
        self.default_limits
    }

    /// Call an exported function with the tool's default limits.
    ///
    /// The export must take `args.len()` i32 parameters and return one i32.
    pub fn call_i32(&self, export: &str, args: &[i32]) -> Result<i32, SandboxError> {
        self.call_i32_with_limits(export, args, self.default_limits)
    }

    /// Call an exported function with limits for this call.
    ///
    /// Each call creates a new store and a new instance, so it starts with the
    /// full fuel limit and a fresh linear memory. The export must take
    /// `args.len()` i32 parameters and return one i32.
    pub fn call_i32_with_limits(
        &self,
        export: &str,
        args: &[i32],
        limits: SandboxLimits,
    ) -> Result<i32, SandboxError> {
        self.call_i32_with_limits_report(export, args, limits).value
    }

    /// Call an exported function and report the result and the fuel used.
    ///
    /// Fuel used is the call limit minus the fuel that remains in the store.
    /// On error the result holds the sandbox error and fuel used is still the
    /// amount spent before the call stopped.
    pub fn call_i32_with_limits_report(
        &self,
        export: &str,
        args: &[i32],
        limits: SandboxLimits,
    ) -> CallReport {
        let mut store = Store::new(
            &self.engine,
            StoreState {
                memory_cap: limits.memory_bytes,
                memory_denied: false,
            },
        );
        store.limiter(|state| state);
        if let Err(err) = store.set_fuel(limits.fuel) {
            return CallReport {
                value: Err(SandboxError::Engine(err.to_string())),
                fuel_used: 0,
            };
        }
        let value = self.invoke(&mut store, export, args, limits);
        let remaining = store.get_fuel().unwrap_or(limits.fuel);
        let fuel_used = limits.fuel.saturating_sub(remaining);
        CallReport { value, fuel_used }
    }

    fn invoke(
        &self,
        store: &mut Store<StoreState>,
        export: &str,
        args: &[i32],
        limits: SandboxLimits,
    ) -> Result<i32, SandboxError> {
        let instance = match Instance::new(&mut *store, &self.module, &[]) {
            Ok(instance) => instance,
            Err(err) => return Err(classify_error(store, err, limits)),
        };

        let func = instance
            .get_func(&mut *store, export)
            .ok_or_else(|| SandboxError::UnknownExport(export.to_string()))?;

        let ty = func.ty(&*store);
        let params: Vec<ValType> = ty.params().collect();
        let results: Vec<ValType> = ty.results().collect();
        if params.len() != args.len()
            || params.iter().any(|param| !matches!(param, ValType::I32))
            || results.len() != 1
            || !matches!(results[0], ValType::I32)
        {
            return Err(SandboxError::InvalidSignature {
                export: export.to_string(),
                expected: format!("{} i32 params and one i32 result", args.len()),
            });
        }

        let inputs: Vec<Val> = args.iter().map(|value| Val::I32(*value)).collect();
        let mut outputs = [Val::I32(0)];
        if let Err(err) = func.call(&mut *store, &inputs, &mut outputs) {
            return Err(classify_error(store, err, limits));
        }
        if store.data().memory_denied {
            return Err(SandboxError::MemoryLimitExceeded {
                limit_bytes: limits.memory_bytes,
            });
        }
        match outputs[0] {
            Val::I32(value) => Ok(value),
            _ => Err(SandboxError::Trap("unexpected result type".to_string())),
        }
    }
}

/// Result of one wasm tool call and the fuel it used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallReport {
    /// Value returned by the export, or the sandbox error.
    pub value: Result<i32, SandboxError>,
    /// Fuel units spent by this call.
    pub fuel_used: u64,
}

struct StoreState {
    memory_cap: usize,
    memory_denied: bool,
}

impl ResourceLimiter for StoreState {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > self.memory_cap {
            self.memory_denied = true;
            Ok(false)
        } else {
            Ok(true)
        }
    }

    fn table_growing(
        &mut self,
        _current: usize,
        _desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        Ok(true)
    }
}

fn classify_error(
    store: &Store<StoreState>,
    err: wasmtime::Error,
    limits: SandboxLimits,
) -> SandboxError {
    if store.data().memory_denied {
        return SandboxError::MemoryLimitExceeded {
            limit_bytes: limits.memory_bytes,
        };
    }
    if let Some(trap) = err.downcast_ref::<Trap>() {
        if *trap == Trap::OutOfFuel {
            return SandboxError::FuelExhausted { limit: limits.fuel };
        }
        return SandboxError::Trap(trap.to_string());
    }
    if store.get_fuel().map(|fuel| fuel == 0).unwrap_or(false) {
        return SandboxError::FuelExhausted { limit: limits.fuel };
    }
    SandboxError::InstantiationFailed(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADD_WAT: &str = r#"
(module
  (func (export "add") (param i32 i32) (result i32)
    local.get 0
    local.get 1
    i32.add))
"#;

    const SPIN_WAT: &str = r#"
(module
  (func (export "spin") (result i32)
    (loop $forever
      br $forever)
    i32.const 0))
"#;

    const MEMORY_HOG_WAT: &str = r#"
(module
  (memory (export "memory") 1)
  (func (export "hog") (result i32)
    (loop $grow
      (drop (memory.grow (i32.const 1)))
      br $grow)
    i32.const 0))
"#;

    const TRAP_WAT: &str = r#"
(module
  (func (export "boom") (result i32)
    unreachable))
"#;

    fn sandbox() -> ToolSandbox {
        ToolSandbox::new().expect("sandbox engine starts")
    }

    #[test]
    fn valid_tool_returns_expected_value() {
        let tool = sandbox()
            .load_wat(ADD_WAT, SandboxLimits::default())
            .expect("add module loads");
        assert_eq!(tool.call_i32("add", &[2, 40]).unwrap(), 42);
    }

    #[test]
    fn looping_tool_hits_fuel_limit() {
        let limits = SandboxLimits {
            fuel: 100_000,
            ..SandboxLimits::default()
        };
        let tool = sandbox().load_wat(SPIN_WAT, limits).unwrap();
        let err = tool.call_i32("spin", &[]).unwrap_err();
        assert_eq!(err, SandboxError::FuelExhausted { limit: 100_000 });
        assert!(err.to_string().contains("fuel"));
    }

    #[test]
    fn memory_hungry_tool_hits_memory_cap() {
        let cap = 4 * 64 * 1024;
        let limits = SandboxLimits {
            memory_bytes: cap,
            ..SandboxLimits::default()
        };
        let tool = sandbox().load_wat(MEMORY_HOG_WAT, limits).unwrap();
        let err = tool.call_i32("hog", &[]).unwrap_err();
        assert_eq!(err, SandboxError::MemoryLimitExceeded { limit_bytes: cap });
        assert!(err.to_string().contains("memory"));
    }

    #[test]
    fn bad_module_returns_bad_module_error() {
        let err = sandbox()
            .load_wat("(module (func (export \"broken\"", SandboxLimits::default())
            .unwrap_err();
        assert!(
            matches!(err, SandboxError::BadModule(_)),
            "unexpected error: {err}"
        );
        assert!(err.to_string().contains("bad wasm module"));
    }

    #[test]
    fn unknown_export_returns_unknown_export_error() {
        let tool = sandbox()
            .load_wat(ADD_WAT, SandboxLimits::default())
            .unwrap();
        let err = tool.call_i32("missing", &[1, 2]).unwrap_err();
        assert_eq!(err, SandboxError::UnknownExport("missing".to_string()));
        assert!(err.to_string().contains("unknown export"));
    }

    #[test]
    fn wrong_signature_returns_invalid_signature_error() {
        let tool = sandbox()
            .load_wat(ADD_WAT, SandboxLimits::default())
            .unwrap();
        let err = tool.call_i32("add", &[1]).unwrap_err();
        assert!(matches!(err, SandboxError::InvalidSignature { .. }));
    }

    #[test]
    fn trap_returns_trap_error() {
        let tool = sandbox()
            .load_wat(TRAP_WAT, SandboxLimits::default())
            .unwrap();
        let err = tool.call_i32("boom", &[]).unwrap_err();
        assert!(
            matches!(err, SandboxError::Trap(_)),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn limits_can_be_overridden_per_call() {
        // A module that returns after 200 loop rounds. It needs more fuel than
        // the small per-call limit, but finishes under the default limit.
        const COUNT_WAT: &str = r#"
(module
  (func (export "count") (result i32)
    (local $n i32)
    (loop $next
      local.get $n
      i32.const 1
      i32.add
      local.tee $n
      i32.const 200
      i32.lt_u
      br_if $next)
    local.get $n))
"#;
        let tool = sandbox()
            .load_wat(COUNT_WAT, SandboxLimits::default())
            .unwrap();
        let small = SandboxLimits {
            fuel: 200,
            ..SandboxLimits::default()
        };
        let err = tool.call_i32_with_limits("count", &[], small).unwrap_err();
        assert_eq!(err, SandboxError::FuelExhausted { limit: 200 });
        assert_eq!(tool.call_i32("count", &[]).unwrap(), 200);
    }

    #[test]
    fn normal_call_succeeds_after_fuel_and_memory_failures() {
        let sandbox = sandbox();
        let spin = sandbox
            .load_wat(
                SPIN_WAT,
                SandboxLimits {
                    fuel: 1_000,
                    ..SandboxLimits::default()
                },
            )
            .unwrap();
        assert!(matches!(
            spin.call_i32("spin", &[]),
            Err(SandboxError::FuelExhausted { .. })
        ));

        let hog = sandbox
            .load_wat(
                MEMORY_HOG_WAT,
                SandboxLimits {
                    memory_bytes: 2 * 64 * 1024,
                    ..SandboxLimits::default()
                },
            )
            .unwrap();
        assert!(matches!(
            hog.call_i32("hog", &[]),
            Err(SandboxError::MemoryLimitExceeded { .. })
        ));

        let add = sandbox.load_wat(ADD_WAT, SandboxLimits::default()).unwrap();
        assert_eq!(add.call_i32("add", &[20, 22]).unwrap(), 42);
        assert_eq!(add.call_i32("add", &[1, 2]).unwrap(), 3);
    }
}
