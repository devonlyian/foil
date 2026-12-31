//! The only capabilities an extension receives.

use foil_extensions::protocol::{FailureCode, FromHost, Mode, ToHost};
use rquickjs::{
    Ctx, Error, Exception, Function, Object, Persistent, Promise, Value, function::Rest,
};

use super::{Phase, Shared, State, proposal};

pub(super) fn build<'js>(ctx: &Ctx<'js>, state: &Shared) -> rquickjs::Result<Object<'js>> {
    let describe: Function = ctx
        .globals()
        .get::<_, Object>("Reflect")?
        .get("getOwnPropertyDescriptor")?;
    state.borrow_mut().describe = Some(Persistent::save(ctx, describe));

    let shared = state.clone();
    let register = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<()> {
            register(&shared, &ctx, &args.0).map_err(|code| reject(&shared, &ctx, code))
        },
    )?;
    let shared = state.clone();
    let notes = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<Promise<'js>> {
            notes(&shared, &ctx, &args.0).map_err(|code| reject(&shared, &ctx, code))
        },
    )?;
    let shared = state.clone();
    let propose = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<Promise<'js>> {
            propose(&shared, &ctx, &args.0).map_err(|code| reject(&shared, &ctx, code))
        },
    )?;

    let foil = Object::new(ctx.clone())?;
    for (group, name, function) in [
        ("commands", "register", register),
        ("selection", "notes", notes),
        ("edits", "propose", propose),
    ] {
        let object = Object::new(ctx.clone())?;
        object.set(name, function)?;
        foil.set(group, object)?;
    }
    Ok(foil)
}

/// Latches the violation and throws an error without any host detail.
fn reject(state: &Shared, ctx: &Ctx<'_>, code: FailureCode) -> Error {
    state.borrow_mut().failure.get_or_insert(code);
    Exception::throw_message(ctx, "foil: request refused")
}

fn register<'js>(state: &Shared, ctx: &Ctx<'js>, args: &[Value<'js>]) -> Result<(), FailureCode> {
    let invalid = FailureCode::Registration;
    let [id, handler] = args else {
        return Err(invalid);
    };
    let id = id
        .as_string()
        .and_then(|id| id.to_string().ok())
        .ok_or(invalid)?;
    let handler = handler.as_function().ok_or(invalid)?;
    let mut state = state.borrow_mut();
    if state.phase != Phase::Activating
        || !state.commands.contains(&id)
        || state.handlers.iter().any(|(known, _)| *known == id)
    {
        return Err(invalid);
    }
    let handler = Persistent::save(ctx, handler.clone());
    state.handlers.push((id, handler));
    Ok(())
}

/// Whether a project request is possible at all right now.
fn available(state: &State) -> Result<(), FailureCode> {
    match state.failure {
        Some(code) => Err(code),
        None if state.mode == Mode::Invoke && state.phase == Phase::Handling => Ok(()),
        None => Err(FailureCode::Forbidden),
    }
}

/// Sends one request and waits for the parent's single answer.
fn exchange(state: &mut State, message: &FromHost) -> Result<ToHost, FailureCode> {
    let answer = state
        .channel
        .send(message)
        .and_then(|()| state.channel.receive());
    match answer {
        Ok(ToHost::Refused {}) => Err(FailureCode::Forbidden),
        Ok(answer) => Ok(answer),
        Err(error) => {
            state.broken = Some(error);
            Err(FailureCode::Forbidden)
        }
    }
}

fn protocol_broken(state: &mut State) -> FailureCode {
    state.broken = Some(crate::HostError::Protocol);
    FailureCode::Forbidden
}

fn resolved<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Promise<'js>, FailureCode> {
    let engine = |_| FailureCode::ResourceLimit;
    let (promise, resolve, _) = ctx.promise().map_err(engine)?;
    resolve.call::<_, ()>((value,)).map_err(engine)?;
    Ok(promise)
}

fn notes<'js>(
    state: &Shared,
    ctx: &Ctx<'js>,
    args: &[Value<'js>],
) -> Result<Promise<'js>, FailureCode> {
    let json = {
        let mut state = state.borrow_mut();
        available(&state)?;
        if !args.is_empty() || state.selection.is_some() {
            return Err(FailureCode::Forbidden);
        }
        let ToHost::Selection { revision, note_ids } =
            exchange(&mut state, &FromHost::ReadNotes {})?
        else {
            return Err(protocol_broken(&mut state));
        };
        let ids: Vec<_> = note_ids.iter().map(u64::to_string).collect();
        let json = serde_json::json!({ "revision": revision.to_string(), "noteIds": ids });
        state.selection = Some((revision, note_ids));
        json.to_string()
    };
    // Parsing defines own properties, so extension prototype setters do not run.
    let value = ctx
        .json_parse(json)
        .map_err(|_| FailureCode::ResourceLimit)?;
    resolved(ctx, value)
}

fn propose<'js>(
    state: &Shared,
    ctx: &Ctx<'js>,
    args: &[Value<'js>],
) -> Result<Promise<'js>, FailureCode> {
    available(&state.borrow())?;
    let [input] = args else {
        return Err(FailureCode::InvalidProposal);
    };
    let describe = state
        .borrow()
        .describe
        .clone()
        .and_then(|describe| describe.restore(ctx).ok())
        .ok_or(FailureCode::ResourceLimit)?;
    // An engine error raised while reading can run `Error.prepareStackTrace`,
    // so no borrow is held here.
    let input = proposal::parse(&describe, input).ok_or(FailureCode::InvalidProposal)?;
    {
        let mut state = state.borrow_mut();
        // Such a hook may have made another call while the argument was read.
        available(&state)?;
        let valid = !state.proposed
            && state
                .selection
                .as_ref()
                .is_some_and(|(revision, ids)| input.validate(*revision, ids));
        if !valid {
            return Err(FailureCode::InvalidProposal);
        }
        state.proposed = true;
        let ToHost::Accepted {} = exchange(&mut state, &FromHost::Propose(input))? else {
            return Err(protocol_broken(&mut state));
        };
    }
    resolved(ctx, Value::new_undefined(ctx.clone()))
}
