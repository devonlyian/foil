//! Strict, bounded conversion of a JavaScript argument into the wire proposal.

use foil_extensions::protocol::{Operation, ProposalInput};
use rquickjs::{Atom, Filter, Object, Value};

const LIMIT: usize = 256;

/// Returns `None` for any missing, extra or mistyped part; nothing is dropped.
pub(super) fn parse(value: &Value<'_>) -> Option<ProposalInput> {
    let input = record(value, &["baseRevision", "operations"])?;
    let base_revision = decimal(&input.get("baseRevision").ok()?)?;
    let operations = list(&input.get("operations").ok()?)?
        .iter()
        .map(operation)
        .collect::<Option<_>>()?;
    Some(ProposalInput {
        base_revision,
        operations,
    })
}

fn operation(value: &Value<'_>) -> Option<Operation> {
    let operation = record(value, &["kind", "noteIds", "semitones"])?;
    let kind: Value = operation.get("kind").ok()?;
    if kind.as_string()?.to_string().ok()? != "transpose" {
        return None;
    }
    let note_ids = list(&operation.get("noteIds").ok()?)?
        .iter()
        .map(decimal)
        .collect::<Option<_>>()?;
    let semitones: Value = operation.get("semitones").ok()?;
    let semitones = semitones.as_number()?;
    if semitones.fract() != 0.0 || !(-127.0..=127.0).contains(&semitones) {
        return None;
    }
    Some(Operation::Transpose {
        note_ids,
        semitones: semitones as i16,
    })
}

/// A plain object whose own properties are exactly `keys`.
fn record<'js>(value: &Value<'js>, keys: &[&str]) -> Option<Object<'js>> {
    if value.is_proxy() || value.is_array() || value.is_function() {
        return None;
    }
    let object = value.as_object()?;
    if has_symbols(object) {
        return None;
    }
    let mut found = 0;
    for key in object.own_keys::<String>(Filter::new().string()) {
        if !keys.contains(&key.ok()?.as_str()) {
            return None;
        }
        found += 1;
    }
    (found == keys.len()).then(|| object.clone())
}

/// The elements of a dense array of at most `LIMIT` items and no other properties.
fn list<'js>(value: &Value<'js>) -> Option<Vec<Value<'js>>> {
    if value.is_proxy() {
        return None;
    }
    let array = value.as_array()?;
    let length = array.len();
    if !(1..=LIMIT).contains(&length)
        || has_symbols(array.as_object())
        // The only string key besides the indices is `length`.
        || array.as_object().own_keys::<Atom>(Filter::new().string()).count() != length + 1
    {
        return None;
    }
    (0..length).map(|index| array.get(index).ok()).collect()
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
