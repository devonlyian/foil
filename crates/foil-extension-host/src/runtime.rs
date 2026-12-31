//! One bounded QuickJS runtime for one probe or command invocation.

mod api;
mod proposal;
#[cfg(test)]
mod tests;

use std::{
    cell::{Cell, RefCell},
    io::{Read, Write},
    rc::Rc,
    time::{Duration, Instant},
};

use foil_extensions::protocol::{FailureCode, FromHost, Mode, Start};
use rquickjs::{Context, Ctx, Error, Function, Module, Object, Persistent, Runtime, Value};

use crate::{HostError, channel::Channel};

const MEMORY_LIMIT: usize = 32 * 1024 * 1024;
const STACK_LIMIT: usize = 256 * 1024;
const TIME_LIMIT: Duration = Duration::from_secs(1);
/// Host additions of the engine that are not part of ECMAScript.
const HOST_GLOBALS: [&str; 5] = [
    "performance",
    "queueMicrotask",
    "atob",
    "btoa",
    "DOMException",
];

#[derive(Clone, Copy, Eq, PartialEq)]
enum Phase {
    Loading,
    Activating,
    Handling,
}

struct State {
    channel: Channel,
    mode: Mode,
    commands: Vec<String>,
    phase: Phase,
    /// Must be emptied before the runtime is dropped.
    handlers: Vec<(String, Persistent<Function<'static>>)>,
    /// The engine's own-property reader, captured before extension code runs.
    /// Must be emptied before the runtime is dropped.
    describe: Option<Persistent<Function<'static>>>,
    selection: Option<(u64, Vec<u64>)>,
    proposed: bool,
    /// The first violation. Catching the thrown error in JavaScript does not clear it.
    failure: Option<FailureCode>,
    /// The parent broke the protocol, so nothing more may be written.
    broken: Option<HostError>,
}

type Shared = Rc<RefCell<State>>;

pub(crate) fn serve(input: Box<dyn Read>, output: Box<dyn Write>) -> Result<(), HostError> {
    let (channel, start) = Channel::open(input, output)?;
    let Start {
        mode,
        source,
        commands,
        command,
    } = start;
    let state = Rc::new(RefCell::new(State {
        channel,
        mode,
        commands,
        phase: Phase::Loading,
        handlers: Vec::new(),
        describe: None,
        selection: None,
        proposed: false,
        failure: None,
        broken: None,
    }));
    let outcome = execute(&state, source, command.as_deref());
    let mut state = state.borrow_mut();
    if let Some(error) = state.broken.take() {
        return Err(error);
    }
    match state.failure.map_or(outcome, Err) {
        Ok(()) => state.channel.send(&FromHost::Done {}),
        Err(code) => {
            state.channel.send(&FromHost::Failed { code })?;
            Err(HostError::Extension(code))
        }
    }
}

fn execute(state: &Shared, source: String, command: Option<&str>) -> Result<(), FailureCode> {
    let engine = |_| FailureCode::ResourceLimit;
    let runtime = Runtime::new().map_err(engine)?;
    runtime.set_memory_limit(MEMORY_LIMIT);
    runtime.set_max_stack_size(STACK_LIMIT);

    let interrupted = Rc::new(Cell::new(false));
    let flag = Rc::clone(&interrupted);
    let deadline = Instant::now() + TIME_LIMIT;
    runtime.set_interrupt_handler(Some(Box::new(move || {
        let expired = Instant::now() >= deadline;
        if expired {
            flag.set(true);
        }
        expired
    })));

    let unhandled = Rc::new(Cell::new(0_usize));
    let count = Rc::clone(&unhandled);
    runtime.set_host_promise_rejection_tracker(Some(Box::new(move |_, _, _, handled| {
        count.set(if handled {
            count.get().saturating_sub(1)
        } else {
            count.get() + 1
        });
    })));

    let context = Context::full(&runtime).map_err(engine)?;
    let result = run_phases(&runtime, &context, state, source, command);
    context.with(|ctx| {
        let mut state = state.borrow_mut();
        state.handlers.clear();
        state.describe = None;
        // Release an exception that was thrown but never taken.
        ctx.catch();
    });
    if interrupted.get() {
        return Err(FailureCode::ResourceLimit);
    }
    result?;
    if unhandled.get() != 0 {
        return Err(FailureCode::Exception);
    }
    Ok(())
}

/// What the module phase hands to activation.
struct Loaded {
    foil: Persistent<Object<'static>>,
    activate: Persistent<Function<'static>>,
}

/// Runs module evaluation, activation and the handler. A job left queued by one
/// phase would otherwise run with the privileges of the next, so it fails the run.
fn run_phases(
    runtime: &Runtime,
    context: &Context,
    state: &Shared,
    source: String,
    command: Option<&str>,
) -> Result<(), FailureCode> {
    // The runtime cannot be asked for pending jobs while a context is entered.
    let drained = || {
        if runtime.is_job_pending() {
            Err(FailureCode::Exception)
        } else {
            Ok(())
        }
    };
    let loaded = context.with(|ctx| load(&ctx, state, source))?;
    drained()?;
    context.with(|ctx| activate(&ctx, state, loaded))?;
    drained()?;
    if let Some(command) = command {
        context.with(|ctx| handle(&ctx, state, command))?;
        drained()?;
    }
    Ok(())
}

fn load(ctx: &Ctx<'_>, state: &Shared, source: String) -> Result<Loaded, FailureCode> {
    let failed = |fallback| move |error| classify(ctx, error, fallback);
    let globals = ctx.globals();
    for name in HOST_GLOBALS {
        globals
            .remove(name)
            .map_err(failed(FailureCode::Exception))?;
    }
    // Built before any extension code runs, from engine primitives only.
    let foil = api::build(ctx, state).map_err(failed(FailureCode::Exception))?;

    let (module, loaded) = Module::declare(ctx.clone(), "main.js", source)
        .and_then(Module::eval)
        .map_err(failed(FailureCode::InvalidModule))?;
    loaded
        .finish::<Value>()
        .map_err(failed(FailureCode::Exception))?;
    let activate: Value = module
        .get("activate")
        .map_err(failed(FailureCode::InvalidModule))?;
    let activate = activate.as_function().ok_or(FailureCode::InvalidModule)?;
    Ok(Loaded {
        foil: Persistent::save(ctx, foil),
        activate: Persistent::save(ctx, activate.clone()),
    })
}

fn activate(ctx: &Ctx<'_>, state: &Shared, loaded: Loaded) -> Result<(), FailureCode> {
    let failed = |error| classify(ctx, error, FailureCode::Exception);
    let foil = loaded.foil.restore(ctx).map_err(failed)?;
    let activate = loaded.activate.restore(ctx).map_err(failed)?;
    state.borrow_mut().phase = Phase::Activating;
    activate.call((foil,)).and_then(settle).map_err(failed)?;

    let mut state = state.borrow_mut();
    state.phase = Phase::Handling;
    if state.handlers.len() != state.commands.len() {
        return Err(FailureCode::Registration);
    }
    // A latched violation ends the run before the command starts.
    state.failure.map_or(Ok(()), Err)
}

fn handle(ctx: &Ctx<'_>, state: &Shared, command: &str) -> Result<(), FailureCode> {
    let handler = state
        .borrow()
        .handlers
        .iter()
        .find(|(id, _)| id == command)
        .map(|(_, handler)| handler.clone())
        .ok_or(FailureCode::Registration)?;
    handler
        .restore(ctx)
        .and_then(|handler| handler.call::<_, Value>(()))
        .and_then(settle)
        .map_err(|error| classify(ctx, error, FailureCode::Exception))
}

/// Drives the job queue until a returned promise settles.
fn settle(value: Value<'_>) -> rquickjs::Result<()> {
    if let Some(promise) = value.as_promise() {
        promise.finish::<Value>()?;
    }
    Ok(())
}

/// Reduces an engine error to a reason code; no extension text leaves the child.
fn classify(ctx: &Ctx<'_>, error: Error, fallback: FailureCode) -> FailureCode {
    match error {
        Error::Allocation => FailureCode::ResourceLimit,
        Error::Exception => {
            let thrown = ctx.catch();
            // QuickJS throws `null` when it cannot even allocate the error.
            let exhausted = thrown.is_null()
                || thrown
                    .as_exception()
                    .and_then(|exception| exception.message())
                    .is_some_and(|message| {
                        message == "out of memory" || message == "Maximum call stack size exceeded"
                    });
            if exhausted {
                FailureCode::ResourceLimit
            } else {
                fallback
            }
        }
        _ => fallback,
    }
}
