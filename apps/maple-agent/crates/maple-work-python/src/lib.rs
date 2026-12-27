//! Run one phone chat's CPython scratchpad. The only inputs to the interpreter
//! are build-time assets, code and host replies. Treat every guest byte as
//! untrusted. The embedding app owns authorization, UI and asynchronous work.
mod wasi;

use std::time::{Duration, Instant};
use wasmi::{
    CompilationMode, Config, Engine, Linker, Memory, Module, ResumableCall, ResumableCallHostTrap,
    Store, Val,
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
    returned: Vec<Val>,
    in_cell: bool,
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
pub const CHECKPOINT_LIMIT: usize = 2 * 1024 * 1024;

impl Runtime {
    /// Only call with the pinned CPython command compiled by the build script.
    pub fn new(command: &'static [u8], library: &'static [u8]) -> Result<Self> {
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

    pub fn start(&self, running: impl Fn() -> bool) -> Result<Session> {
        if !running() {
            return Err(Cancelled);
        }
        let now = Instant::now();
        let mut store = Store::new(&self.engine, wasi::State::new(self.library));
        store.limiter(|s| &mut s.limits);
        store.set_fuel(SLICE)?;
        let instance = self
            .linker
            .instantiate_and_start(&mut store, &self.module)?;
        let memory = instance.get_memory(&store, "memory").ok_or(Interrupted)?;
        let func = instance.get_func(&store, "_start").ok_or(Interrupted)?;
        let mut returned = vec![Val::I32(0); func.ty(&store).results().len()];
        let pending = func.call_resumable(&mut store, &[], &mut returned)?;
        let mut session = Session {
            store,
            memory,
            waiting: None,
            returned,
            in_cell: false,
            fuel: FUEL,
            time: TIME,
            calls: 0,
            transferred: 0,
        };
        let frame = session.drive(pending, now, SLICE, running)?;
        if frame != b"B1" {
            return Err(Interrupted);
        }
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
        if self.in_cell || source.is_empty() || source.len() > CODE_LIMIT {
            return Err(Limit);
        }
        self.in_cell = true;
        self.fuel = FUEL;
        self.time = TIME;
        self.calls = 0;
        self.transferred = 0;
        self.send(source.as_bytes(), running)
    }

    pub fn reply(&mut self, response: &[u8], running: impl Fn() -> bool) -> Result<Step> {
        if !self.in_cell {
            return Err(Interrupted);
        }
        self.send(response, running)
    }

    /// Opaque data from the guest. Never interpret it on the host or return
    /// it to the model. As with run, discard this session on any failure.
    pub fn checkpoint(&mut self, running: impl Fn() -> bool) -> Result<Vec<u8>> {
        let mut frame = self.control(b"\xffS", running)?;
        if frame[0] != b'S' || frame.len() > CHECKPOINT_LIMIT + 1 {
            return Err(Interrupted);
        }
        frame.remove(0);
        Ok(frame)
    }

    /// Only called on a fresh interpreter. Loading never dispatches a host
    /// request, even if an untrusted guest sends one instead of an ack.
    pub fn restore(&mut self, data: &[u8], running: impl Fn() -> bool) -> Result<()> {
        if data.is_empty() || data.len() > CHECKPOINT_LIMIT {
            return Err(Limit);
        }
        let request = [b"\xffL".as_slice(), data].concat();
        if self.control(&request, running)? != b"L" {
            return Err(Interrupted);
        }
        Ok(())
    }

    fn control(&mut self, request: &[u8], running: impl Fn() -> bool) -> Result<Vec<u8>> {
        if self.in_cell {
            return Err(Interrupted);
        }
        self.fuel = FUEL;
        // Large containers still have to pass the guest's stricter capture
        // budget. No host tools are available during either operation.
        self.time = Duration::from_secs(3);
        self.transferred = 0;
        self.exchange(request, running)
    }

    fn exchange(&mut self, bytes: &[u8], running: impl Fn() -> bool) -> Result<Vec<u8>> {
        if !running() {
            return Err(Cancelled);
        }
        let start = Instant::now();
        let pending = self.waiting.take().ok_or(Interrupted)?;
        self.transferred = self.transferred.saturating_add(bytes.len());
        if self.transferred > BYTES {
            return Err(Limit);
        }
        wasi::respond(&mut self.store, self.memory, bytes)?;
        let credit = SLICE.min(self.fuel);
        self.store.set_fuel(credit)?;
        let status = pending.resume(&mut self.store, &[Val::I32(0)], &mut self.returned)?;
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
            b'Q' => {
                self.calls += 1;
                if self.calls > 64 {
                    return Err(Limit);
                }
                Ok(Step::Request(frame))
            }
            b'R' | b'E' if frame.len() <= OUTPUT_LIMIT => {
                self.in_cell = false;
                let text = String::from_utf8(frame).map_err(|_| Interrupted)?;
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
                ResumableCall::Finished => return Err(Interrupted),
                ResumableCall::OutOfFuel(next) => {
                    if next.required_fuel() > self.fuel {
                        return Err(Limit);
                    }
                    credit = SLICE.max(next.required_fuel()).min(self.fuel);
                    self.store.set_fuel(credit)?;
                    status = next.resume(&mut self.store, &mut self.returned)?;
                }
                ResumableCall::HostTrap(next) => {
                    let state = self.store.data_mut();
                    if !state.paused() {
                        return Err(Interrupted);
                    }
                    let mut frame = std::mem::take(&mut state.out);
                    if !(5..=wasi::FRAME + 4).contains(&frame.len())
                        || u32::from_le_bytes(frame[..4].try_into().unwrap()) as usize
                            != frame.len() - 4
                    {
                        return Err(Interrupted);
                    }
                    self.waiting = Some(next);
                    self.time = self.time.saturating_sub(started.elapsed());
                    frame.drain(..4);
                    return Ok(frame);
                }
            }
        }
    }
}

impl Runtime {
    pub const BUNDLED: bool = cfg!(phone_python);

    #[cfg(phone_python)]
    pub fn bundled() -> Result<&'static Self> {
        static RUNTIME: std::sync::OnceLock<Result<Runtime>> = std::sync::OnceLock::new();
        RUNTIME
            .get_or_init(|| {
                Self::new(
                    include_bytes!(concat!(env!("WORK_PHONE_PYTHON_DIR"), "/python.wasm")),
                    include_bytes!(concat!(env!("WORK_PHONE_PYTHON_DIR"), "/python314.zip")),
                )
            })
            .as_ref()
            .map_err(|e| *e)
    }

    #[cfg(not(phone_python))]
    pub fn bundled() -> Result<&'static Self> {
        Err(Interrupted)
    }
}
