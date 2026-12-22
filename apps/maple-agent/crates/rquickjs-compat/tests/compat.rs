//! `execute_pending_job` as CUA's `run_script` calls it, and scripts that
//! corrupted memory in the QuickJS sources of rquickjs-sys 0.14.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rquickjs::{Context, Runtime};

fn eval_i32(source: &str) -> i32 {
    let runtime = Runtime::new().unwrap();
    let context = Context::full(&runtime).unwrap();
    context.with(|ctx| ctx.eval::<i32, _>(source).unwrap())
}

#[test]
fn pending_jobs_run_to_an_empty_queue() {
    let runtime = Runtime::new().unwrap();
    let context = Context::full(&runtime).unwrap();
    assert!(!runtime.execute_pending_job().unwrap());
    context.with(|ctx| {
        ctx.eval::<(), _>(
            "globalThis.steps = 0;
             (async () => { for (let i = 0; i < 5; i++) { await null; steps++; } })();",
        )
        .unwrap();
    });
    while runtime.execute_pending_job().unwrap() {}
    assert_eq!(context.with(|ctx| ctx.eval::<i32, _>("steps").unwrap()), 5);
}

#[test]
fn a_failed_job_is_reported_and_the_rest_still_run() {
    let runtime = Runtime::new().unwrap();
    let context = Context::full(&runtime).unwrap();
    context.with(|ctx| {
        ctx.eval::<(), _>(
            "globalThis.after = 0;
             queueMicrotask(() => { throw new Error('first'); });
             queueMicrotask(() => { after = 1; });",
        )
        .unwrap();
    });
    assert!(runtime.execute_pending_job().is_err());
    while runtime.execute_pending_job().unwrap() {}
    assert_eq!(context.with(|ctx| ctx.eval::<i32, _>("after").unwrap()), 1);
}

#[test]
fn an_interrupt_stops_a_job_that_never_ends() {
    let runtime = Runtime::new().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let context = Context::full(&runtime).unwrap();
    context.with(|ctx| {
        ctx.eval::<(), _>("queueMicrotask(() => { for (;;) {} });")
            .unwrap();
    });
    let seen = stop.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || seen.load(Ordering::SeqCst))));
    stop.store(true, Ordering::SeqCst);
    assert!(runtime.execute_pending_job().is_err());
}

#[test]
fn a_full_heap_does_not_stop_draining() {
    let runtime = Runtime::new().unwrap();
    runtime.set_memory_limit(8 * 1024 * 1024);
    let context = Context::full(&runtime).unwrap();
    context.with(|ctx| {
        ctx.eval::<(), _>(
            "globalThis.kept = [];
             queueMicrotask(() => { for (;;) kept.push(new Array(1000).fill(1)); });",
        )
        .unwrap();
    });
    assert!(runtime.execute_pending_job().is_err());
    assert!(!runtime.execute_pending_job().unwrap());
}

/// quickjs-ng b15a5f1, from its own regression test.
#[test]
fn clearing_a_map_that_holds_its_own_iterator_is_safe() {
    let size = eval_i32(
        "const m = new Map();
         m.set('a', 0);
         m.set('b', 0);
         let it = m.keys();
         it.next();
         it.next();
         m.delete('b');
         m.set('a', it);
         it = null;
         m.clear();
         m.size",
    );
    assert_eq!(size, 0);
}

/// quickjs-ng b3f3934, from its own regression test.
#[test]
fn unregistering_a_held_target_is_safe() {
    let done = eval_i32(
        "const registry = new FinalizationRegistry(() => {});
         const token = {};
         const first = {};
         let second = {};
         registry.register(first, second, token);
         registry.register(second, 42, token);
         second = undefined;
         registry.unregister(token);
         1",
    );
    assert_eq!(done, 1);
}
