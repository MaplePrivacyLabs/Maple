//! A WASI Preview 1 adapter for our single build-time CPython reactor.
//! Only /lib/python314.zip exists. Guest stdio is a bounded request channel,
//! never process stdio. Unknown operations have no authority.
use std::{collections::VecDeque, time::Instant};
use wasmi::{
    Caller, Error, Extern, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder, Val,
};
const PROGRAM: &str = include_str!("../python/worker.py");
const ARGS: &[&str] = &[
    "/usr/local/bin/python3",
    "-u",
    "-P",
    "-B",
    "-S",
    "-c",
    PROGRAM,
    include_str!("../python/maple.py"),
];
const ENV: &[&str] = &[
    "PWD=/",
    "PYTHONHOME=/",
    "PYTHONPATH=/lib/python314.zip",
    "PYTHONDONTWRITEBYTECODE=1",
    "PYTHONUTF8=1",
];
pub const CAP: usize = 80 * 1024 * 1024;
pub const FRAME: usize = 6 * 1024 * 1024 + 1024;
const MAX_IO: usize = FRAME + 4;
const BADF: i32 = 8;
const INVAL: i32 = 28;
const MISS: i32 = 44;
const NO: i32 = 76;

pub struct State {
    pub limits: StoreLimits,
    epoch: Instant,
    pub elapsed: u64,
    library: &'static [u8],
    pub cursors: [Option<u64>; 32],
    pending: Option<(usize, usize, usize)>,
    input: VecDeque<u8>,
    out: Vec<u8>,
}
impl State {
    pub fn new(library: &'static [u8]) -> Self {
        Self {
            limits: StoreLimitsBuilder::new()
                .memory_size(CAP)
                .instances(1)
                .tables(1)
                .memories(1)
                .table_elements(8192)
                .build(),
            epoch: Instant::now(),
            elapsed: 0,
            library,
            cursors: [None; 32],
            input: VecDeque::new(),
            pending: None,
            out: vec![],
        }
    }
    pub fn queue(&mut self, msg: &[u8]) -> Result<(), Error> {
        if msg.is_empty() || msg.len() > FRAME || !self.input.is_empty() {
            return Err(err());
        }
        self.input.extend((msg.len() as u32).to_le_bytes());
        self.input.extend(msg);
        Ok(())
    }
    pub fn nanos(&self) -> u64 {
        self.elapsed
            .saturating_add(self.epoch.elapsed().as_nanos() as u64)
    }
    pub fn frame(&mut self) -> super::Result<Vec<u8>> {
        let mut frame = std::mem::take(&mut self.out);
        if !self.input.is_empty()
            || !(5..=MAX_IO).contains(&frame.len())
            || u32::from_le_bytes(frame[..4].try_into().unwrap()) as usize != frame.len() - 4
        {
            return Err(super::Interrupted);
        }
        frame.drain(..4);
        Ok(frame)
    }
    pub fn paused(&self) -> bool {
        self.pending.is_some()
    }
}
fn err() -> Error {
    Error::new("unsupported WASI operation or frame")
}
pub fn respond(store: &mut Store<State>, m: Memory, msg: &[u8]) -> Result<(), Error> {
    store.data_mut().queue(msg)?;
    let (dst, len, rd) = store.data_mut().pending.take().ok_or_else(err)?;
    let input = &mut store.data_mut().input;
    let n = input.len().min(len);
    let data: Vec<u8> = input.drain(..n).collect();
    m.write(&mut *store, dst, &data)?;
    m.write(&mut *store, rd, &(n as u32).to_le_bytes())?;
    Ok(())
}
pub fn link(module: &Module, linker: &mut Linker<State>) -> Result<(), Error> {
    for i in module.imports() {
        let f = i.name().to_owned();
        if i.module() != "wasi_snapshot_preview1" {
            return Err(err());
        }
        linker.func_new(
            i.module(),
            i.name(),
            i.ty().func().ok_or_else(err)?.clone(),
            move |mut c, p, r| {
                if f == "proc_exit" {
                    return Err(Error::i32_exit(p[0].i32().ok_or_else(err)?));
                }
                let memory = c
                    .get_export("memory")
                    .and_then(Extern::into_memory)
                    .ok_or_else(err)?;
                let mut v = [0usize; 9];
                for (x, a) in v.iter_mut().zip(p) {
                    *x = if let Some(i) = a.i32() {
                        i as u32 as usize
                    } else {
                        a.i64().ok_or_else(err)? as usize
                    }
                }
                let y = call(&mut c, memory, &f, v)?;
                r[0] = Val::I32(y);
                Ok(())
            },
        )?;
    }
    Ok(())
}
fn call(c: &mut Caller<'_, State>, m: Memory, f: &str, a: [usize; 9]) -> Result<i32, Error> {
    macro_rules! put {
        ($d:expr,$v:expr) => {
            m.write(&mut *c, $d, $v)?
        };
    }
    macro_rules! get4 {
        ($s:expr) => {{
            let mut b = [0u8; 4];
            m.read(&*c, $s, &mut b)?;
            u32::from_le_bytes(b) as usize
        }};
    }
    let fd = a[0];
    let kind = match fd {
        0..=2 => 2,
        3 => 3,
        4..=31 if c.data().cursors[fd].is_some() => 4,
        _ => 0,
    };
    let pkg = c.data().library;
    let stat = |ty: u8| {
        let mut b = [0u8; 64];
        b[0] = 1;
        b[8] = ty;
        b[16] = ty;
        b[24] = 1;
        if ty == 4 {
            b[32..40].copy_from_slice(&(pkg.len() as u64).to_le_bytes())
        }
        b
    };
    match f {
        "args_sizes_get" | "environ_sizes_get" | "args_get" | "environ_get" => {
            let args = if f.starts_with("args") { ARGS } else { ENV };
            if f.ends_with("sizes_get") {
                put!(a[0], &(args.len() as u32).to_le_bytes());
                put!(
                    a[1],
                    &(args.iter().map(|x| x.len() + 1).sum::<usize>() as u32).to_le_bytes()
                );
            } else {
                let mut dst = a[1];
                for (j, x) in args.iter().enumerate() {
                    put!(a[0] + 4 * j, &(dst as u32).to_le_bytes());
                    put!(dst, x.as_bytes());
                    dst += x.len();
                    put!(dst, &[0]);
                    dst += 1;
                }
            }
        }
        "random_get" => {
            if a[1] > 1024 {
                return Ok(INVAL);
            }
            let mut data = [0u8; 1024];
            let data = &mut data[..a[1]];
            rand::RngCore::try_fill_bytes(&mut rand::rngs::OsRng, data).map_err(|_| err())?;
            put!(a[0], data)
        }
        "clock_time_get" => {
            let t = if a[0] == 0 {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|_| err())?
                    .as_nanos() as u64
            } else {
                c.data().nanos()
            };
            put!(a[2], &t.to_le_bytes())
        }
        "clock_res_get" => put!(a[1], &1_000u64.to_le_bytes()),
        "fd_prestat_get" => {
            if fd != 3 {
                return Ok(BADF);
            }
            put!(a[1], &[0, 0, 0, 0, 1, 0, 0, 0]);
        }
        "fd_prestat_dir_name" => {
            if fd != 3 || a[2] == 0 {
                return Ok(BADF);
            }
            put!(a[1], b"/")
        }
        "fd_fdstat_get" => {
            if kind == 0 {
                return Ok(BADF);
            }
            let mut b = [0; 24];
            b[0] = kind;
            let read = 2u64 | 4 | 32 | 1 << 21;
            let rights = match fd {
                0 => 2,
                1 | 2 => 64,
                3 => (1 << 13) | (1 << 18) | (1 << 21),
                _ => read,
            };
            b[8..16].copy_from_slice(&rights.to_le_bytes());
            if fd == 3 {
                b[16..].copy_from_slice(&read.to_le_bytes())
            }
            put!(a[1], &b)
        }
        "fd_filestat_get" => {
            if kind == 0 {
                return Ok(BADF);
            }
            put!(a[1], &stat(kind))
        }
        "fd_close" => {
            if kind != 4 {
                return Ok(BADF);
            }
            c.data_mut().cursors[fd] = None
        }
        "fd_read" | "fd_pread" | "fd_write" => {
            if a[2] > 64 {
                return Ok(INVAL);
            }
            let pre = f == "fd_pread";
            let rd = if pre { a[4] } else { a[3] };
            let mut at = if pre {
                a[3]
            } else if kind == 4 {
                c.data().cursors[fd].ok_or_else(err)? as usize
            } else {
                0
            };
            let mut count = 0;
            for j in 0..a[2] {
                let addr = a[1] + 8 * j;
                let ptr = get4!(addr);
                let n = get4!(addr + 4);
                if n == 0 {
                    continue;
                }
                if f == "fd_write" {
                    if fd != 1 && fd != 2 {
                        return Ok(BADF);
                    }
                    if n > MAX_IO || count + n > MAX_IO || c.data().out.len() + n > MAX_IO {
                        return Err(Error::new("output cap"));
                    }
                    if fd == 1 {
                        let (memory, state) = m.data_and_store_mut(&mut *c);
                        state
                            .out
                            .extend_from_slice(memory.get(ptr..ptr + n).ok_or_else(err)?);
                    } else {
                        return Err(Error::new("unexpected interpreter diagnostic"));
                    }
                    count += n;
                } else if fd == 0 && !pre {
                    if c.data().input.is_empty() {
                        if count > 0 {
                            break;
                        }
                        c.data_mut().pending = Some((ptr, n, rd));
                        return Err(Error::new("wait for frame"));
                    }
                    let len = n.min(c.data().input.len());
                    let b: Vec<u8> = c.data_mut().input.drain(..len).collect();
                    put!(ptr, &b);
                    count += len;
                    break;
                } else if kind == 4 {
                    if at >= pkg.len() || count >= MAX_IO {
                        break;
                    }
                    let k = n.min(pkg.len() - at).min(MAX_IO - count);
                    put!(ptr, &pkg[at..at + k]);
                    at += k;
                    count += k;
                    if k < n {
                        break;
                    }
                } else {
                    return Ok(BADF);
                }
            }
            if kind == 4 && !pre {
                c.data_mut().cursors[fd] = Some(at as u64)
            }
            put!(rd, &(count as u32).to_le_bytes())
        }
        "fd_seek" | "fd_tell" => {
            if kind != 4 {
                return Ok(BADF);
            }
            let p = c.data().cursors[fd].ok_or_else(err)?;
            if f == "fd_tell" {
                put!(a[1], &p.to_le_bytes())
            } else {
                let base = match a[2] {
                    0 => 0,
                    1 => p,
                    2 => pkg.len() as u64,
                    _ => return Ok(INVAL),
                };
                let Some(v) = base.checked_add_signed(a[1] as i64) else {
                    return Ok(INVAL);
                };
                c.data_mut().cursors[fd] = Some(v);
                put!(a[3], &v.to_le_bytes())
            }
        }
        "path_open" | "path_filestat_get" => {
            if fd != 3 || a[3] > 320 {
                return Ok(MISS);
            }
            let mut b = [0; 320];
            m.read(&*c, a[2], &mut b[..a[3]])?;
            let path = std::str::from_utf8(&b[..a[3]])
                .map_err(|_| err())?
                .trim_start_matches("./")
                .trim_matches('/');
            let ty = match path {
                ""
                | "."
                | "lib"
                | "lib/python3.14"
                | "usr"
                | "usr/local"
                | "usr/local/lib"
                | "usr/local/lib/python3.14" => 3,
                "lib/python314.zip" | "usr/local/lib/python314.zip" => 4,
                _ => return Ok(MISS),
            };
            if f == "path_filestat_get" {
                put!(a[4], &stat(ty))
            } else {
                if ty != 4 || a[4] != 0 || a[5] & 64 != 0 {
                    return Ok(NO);
                }
                let Some(pos) = (4..32).find(|&i| c.data().cursors[i].is_none()) else {
                    return Ok(33);
                };
                c.data_mut().cursors[pos] = Some(0);
                put!(a[8], &(pos as u32).to_le_bytes())
            }
        }
        "path_readlink" => return Ok(MISS),
        "sched_yield" | "fd_advise" => {}
        _ => return Ok(NO),
    };
    Ok(0)
}
