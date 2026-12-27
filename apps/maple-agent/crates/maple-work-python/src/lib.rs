//! Run one phone chat's CPython scratchpad. The only inputs to the interpreter
//! are build-time assets, code and host replies. Treat every guest byte as
//! untrusted. The embedding app owns authorization, UI and asynchronous work.
mod snapshot;
mod wasi;

pub use snapshot::{CHECKPOINT_LIMIT, IMAGE_ID};

use std::time::{Duration, Instant};
use wasmi::{
    CompilationMode, Config, Engine, Func, Global, Instance, Linker, Memory, Module, ResumableCall,
    ResumableCallHostTrap, Store, Val,
};

/// Shared compilation, never shared interpreter memory.
pub struct Runtime {
    engine: Engine,
    module: Module,
    linker: Linker<wasi::State>,
    library: &'static [u8],
}

pub struct Session {
    store: Store<wasi::State>,
    memory: Memory,
    waiting: Option<ResumableCallHostTrap>,
    cell: Func,
    stack: Global,
    base: i32,
    ready: bool,
    fuel: u64,
    time: Duration,
    calls: usize,
    transferred: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// The host validates this request before it decides whether to reply.
    Request(Vec<u8>),
    Done {
        text: String,
        error: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Cancelled,
    Limit,
    Interrupted,
}

use Failure::{Cancelled, Interrupted, Limit};
type Result<T> = std::result::Result<T, Failure>;

impl From<wasmi::Error> for Failure {
    fn from(_: wasmi::Error) -> Self {
        Interrupted
    }
}

const SLICE: u64 = 1_500_000;
const FUEL: u64 = 110_000_000_000;
const TIME: Duration = Duration::from_secs(18);
const BYTES: usize = 24 * 1024 * 1024;
pub const CODE_LIMIT: usize = 48 * 1024;
pub const OUTPUT_LIMIT: usize = 16 * 1024;

impl Runtime {
    fn new(command: &'static [u8], library: &'static [u8]) -> Result<Self> {
        let mut opts = Config::default();
        opts.consume_fuel(true)
            .set_max_recursion_depth(2048)
            .set_max_stack_height(4 * 1024 * 1024)
            .wasm_multi_memory(false)
            .allow_start_fn(false)
            .compilation_mode(CompilationMode::LazyTranslation);
        let engine = Engine::new(&opts);
        let module = Module::new(&engine, command)?;
        let mut linker = Linker::new(&engine);
        wasi::link(&module, &mut linker)?;
        Ok(Self {
            engine,
            module,
            linker,
            library,
        })
    }

    // Instantiation alone never runs guest code. A restored interpreter has
    // already run both the C runtime initializer and Python bootstrap.
    fn instantiate(&self) -> Result<(Session, Instance)> {
        let mut store = Store::new(&self.engine, wasi::State::new(self.library));
        store.limiter(|s| &mut s.limits);
        store.set_fuel(SLICE)?;
        let instance = self
            .linker
            .instantiate_and_start(&mut store, &self.module)?;
        let memory = instance.get_memory(&store, "memory").ok_or(Interrupted)?;
        let cell = instance.get_func(&store, "cell").ok_or(Interrupted)?;
        let stack = instance
            .get_global(&store, "__stack_pointer")
            .ok_or(Interrupted)?;
        let base = stack.get(&store).i32().ok_or(Interrupted)?;
        Ok((
            Session {
                store,
                memory,
                cell,
                stack,
                base,
                waiting: None,
                ready: false,
                fuel: FUEL,
                time: TIME,
                calls: 0,
                transferred: 0,
            },
            instance,
        ))
    }

    pub fn start(&self, running: impl Fn() -> bool) -> Result<Session> {
        if !running() {
            return Err(Cancelled);
        }
        let now = Instant::now();
        let (mut session, instance) = self.instantiate()?;
        instance
            .get_typed_func::<(), ()>(&session.store, "_initialize")?
            .call(&mut session.store, ())?;
        let boot = instance
            .get_func(&session.store, "boot")
            .ok_or(Interrupted)?;
        let pending = boot.call_resumable(&mut session.store, &[], &mut [])?;
        let frame = session.drive(pending, now, SLICE, running)?;
        if frame != b"B1" || session.waiting.is_some() {
            return Err(Interrupted);
        }
        session.ready = true;
        Ok(session)
    }
}

impl Session {
    /// Current size for the app's idle interpreter cache, excluding shared code.
    pub fn linear_bytes(&self) -> usize {
        self.memory.data_size(&self.store)
    }

    /// The caller must discard the session on any failure. Host wait time
    /// (for example a permission prompt) does not consume guest CPU budget.
    pub fn run(&mut self, source: &str, running: impl Fn() -> bool) -> Result<Step> {
        if !self.ready || source.is_empty() || source.len() > CODE_LIMIT {
            return Err(Limit);
        }
        self.ready = false;
        self.fuel = FUEL;
        self.time = TIME;
        self.calls = 0;
        self.transferred = 0;
        self.send(source.as_bytes(), running)
    }

    pub fn reply(&mut self, response: &[u8], running: impl Fn() -> bool) -> Result<Step> {
        if self.waiting.is_none() {
            return Err(Interrupted);
        }
        self.send(response, running)
    }

    fn exchange(&mut self, bytes: &[u8], running: impl Fn() -> bool) -> Result<Vec<u8>> {
        if !running() {
            return Err(Cancelled);
        }
        let start = Instant::now();
        self.transferred = self.transferred.saturating_add(bytes.len());
        if self.transferred > BYTES {
            return Err(Limit);
        }
        let credit = SLICE.min(self.fuel);
        self.store.set_fuel(credit)?;
        let status = if let Some(pending) = self.waiting.take() {
            wasi::respond(&mut self.store, self.memory, bytes)?;
            pending.resume(&mut self.store, &[Val::I32(0)], &mut [])?
        } else {
            self.store.data_mut().queue(bytes)?;
            self.cell.call_resumable(&mut self.store, &[], &mut [])?
        };
        let frame = self.drive(status, start, credit, running)?;
        self.transferred += frame.len();
        if self.transferred > BYTES {
            return Err(Limit);
        }
        Ok(frame)
    }

    fn send(&mut self, bytes: &[u8], running: impl Fn() -> bool) -> Result<Step> {
        let mut frame = self.exchange(bytes, running)?;
        let tag = frame.remove(0);
        match tag {
            b'Q' if self.waiting.is_some() => {
                self.calls += 1;
                if self.calls > 64 {
                    return Err(Limit);
                }
                Ok(Step::Request(frame))
            }
            b'R' | b'E' if self.waiting.is_none() && frame.len() <= OUTPUT_LIMIT => {
                let text = String::from_utf8(frame).map_err(|_| Interrupted)?;
                self.ready = true;
                Ok(Step::Done {
                    text,
                    error: tag == b'E',
                })
            }
            _ => Err(Interrupted),
        }
    }

    fn drive(
        &mut self,
        mut status: ResumableCall,
        started: Instant,
        mut credit: u64,
        running: impl Fn() -> bool,
    ) -> Result<Vec<u8>> {
        loop {
            if !running() {
                return Err(Cancelled);
            }
            self.fuel = self
                .fuel
                .saturating_sub(credit.saturating_sub(self.store.get_fuel()?));
            if started.elapsed() >= self.time || self.fuel == 0 {
                return Err(Limit);
            }
            match status {
                ResumableCall::Finished => {
                    if self.stack.get(&self.store).i32() != Some(self.base)
                        || self.store.data().paused()
                    {
                        return Err(Interrupted);
                    }
                    break;
                }
                ResumableCall::OutOfFuel(next) => {
                    if next.required_fuel() > self.fuel {
                        return Err(Limit);
                    }
                    credit = SLICE.max(next.required_fuel()).min(self.fuel);
                    self.store.set_fuel(credit)?;
                    status = next.resume(&mut self.store, &mut [])?;
                }
                ResumableCall::HostTrap(next) => {
                    let state = self.store.data_mut();
                    if !state.paused() {
                        return Err(Interrupted);
                    }
                    self.waiting = Some(next);
                    self.time = self.time.saturating_sub(started.elapsed());
                    break;
                }
            }
        }
        self.store.data_mut().frame()
    }
}

impl Runtime {
    pub const BUNDLED: bool = cfg!(phone_python);

    pub fn bundled() -> Result<&'static Self> {
        static RUNTIME: std::sync::OnceLock<Result<Runtime>> = std::sync::OnceLock::new();
        RUNTIME
            .get_or_init(|| {
                let (reactor, library) = bundle()?;
                Self::new(reactor, library)
            })
            .as_ref()
            .map_err(|e| *e)
    }
}

#[cfg(phone_python)]
fn bundle() -> Result<(&'static [u8], &'static [u8])> {
    Ok((
        include_bytes!(concat!(env!("WORK_PHONE_PYTHON_DIR"), "/python.wasm")),
        include_bytes!(concat!(env!("WORK_PHONE_PYTHON_DIR"), "/python314.zip")),
    ))
}

#[cfg(not(phone_python))]
fn bundle() -> Result<(&'static [u8], &'static [u8])> {
    Err(Interrupted)
}
