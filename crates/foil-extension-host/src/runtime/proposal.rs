//! Strict, bounded conversion of a JavaScript argument into the wire proposal.

use foil_extensions::protocol::{Operation, ProposalInput};
use rquickjs::{Atom, Filter, Function, IntoJs, Object, Value};

const LIMIT: usize = 256;

/// Returns `None` for any missing, extra or mistyped part; nothing is dropped.
///
/// `describe` is the engine's `Reflect.getOwnPropertyDescriptor`. Everything is
/// read through it, so holes, inherited slots and accessors are refused without
/// running extension code.
pub(super) fn parse<'js>(describe: &Function<'js>, value: &Value<'js>) -> Option<ProposalInput> {
    let [base_revision, operations] = record(describe, value, ["baseRevision", "operations"])?;
    let base_revision = decimal(&base_revision)?;
    let operations = list(describe, &operations)?
        .iter()
        .map(|value| operation(describe, value))
        .collect::<Option<_>>()?;
    Some(ProposalInput {
        base_revision,
        operations,
    })
}

fn operation<'js>(describe: &Function<'js>, value: &Value<'js>) -> Option<Operation> {
    let [kind, note_ids, semitones] = record(describe, value, ["kind", "noteIds", "semitones"])?;
    if kind.as_string()?.to_string().ok()? != "transpose" {
        return None;
    }
    let note_ids = list(describe, &note_ids)?
        .iter()
        .map(decimal)
        .collect::<Option<_>>()?;
    let semitones = semitones.as_number()?;
    if semitones.fract() != 0.0 || !(-127.0..=127.0).contains(&semitones) {
        return None;
    }
    Some(Operation::Transpose {
        note_ids,
        semitones: semitones as i16,
    })
}

/// The values of an object whose own properties are exactly `keys`, as data.
fn record<'js, const N: usize>(
    describe: &Function<'js>,
    value: &Value<'js>,
    keys: [&str; N],
) -> Option<[Value<'js>; N]> {
    if value.is_proxy() || value.is_array() || value.is_function() {
        return None;
    }
    let object = value.as_object()?;
    if has_symbols(object) || string_keys(object) != N {
        return None;
    }
    keys.iter()
        .map(|key| own_data(describe, object, *key))
        .collect::<Option<Vec<_>>>()?
        .try_into()
        .ok()
}

/// The elements of a dense array of at most `LIMIT` items and no other properties.
fn list<'js>(describe: &Function<'js>, value: &Value<'js>) -> Option<Vec<Value<'js>>> {
    if value.is_proxy() {
        return None;
    }
    let array = value.as_array()?;
    let length = array.len();
    let object = array.as_object();
    // The only string key besides the indices is `length`.
    if !(1..=LIMIT).contains(&length) || has_symbols(object) || string_keys(object) != length + 1 {
        return None;
    }
    (0_u32..)
        .take(length)
        .map(|index| own_data(describe, object, index))
        .collect()
}

/// The value of an own data property; `None` for holes and accessors.
fn own_data<'js>(
    describe: &Function<'js>,
    object: &Object<'js>,
    key: impl IntoJs<'js>,
) -> Option<Value<'js>> {
    let descriptor: Value = describe.call((object.clone(), key)).ok()?;
    let descriptor = descriptor.as_object()?;
    // An accessor's descriptor has no own `value`; reading it would reach the prototype.
    let is_data = descriptor
        .own_keys::<String>(Filter::new().string())
        .any(|name| name.is_ok_and(|name| name == "value"));
    is_data.then(|| descriptor.get("value").ok()).flatten()
}

fn string_keys(object: &Object<'_>) -> usize {
    object.own_keys::<Atom>(Filter::new().string()).count()
}

fn has_symbols(object: &Object<'_>) -> bool {
    object
        .own_keys::<Atom>(Filter::new().symbol())
        .next()
        .is_some()
}

/// A canonical unsigned decimal string, so 64-bit identities stay exact.
fn decimal(value: &Value<'_>) -> Option<u64> {
    let text = value.as_string()?.to_string().ok()?;
    let canonical = text.bytes().all(|byte| byte.is_ascii_digit())
        && (text.len() == 1 || !text.starts_with('0'));
    canonical.then(|| text.parse().ok()).flatten()
}
