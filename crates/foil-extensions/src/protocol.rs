//! The extension pipes carry only single-use identities and bounded plain data.
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{collections::BTreeSet, io::Read};
use uuid::Uuid;

pub const START_LIMIT: usize = 8 * 1024 * 1024;
pub const LIMIT: usize = 128 * 1024;

#[derive(Debug, thiserror::Error)]
#[error("invalid extension frame")]
pub struct WireError;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FailureCode {
    InvalidModule,
    Registration,
    Forbidden,
    InvalidProposal,
    Exception,
    ResourceLimit,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    Probe,
    Invoke,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Start {
    pub mode: Mode,
    pub source: String,
    pub commands: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "command"
    )]
    pub command: Option<String>,
}
fn command<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}
impl Start {
    pub fn valid(&self) -> bool {
        !self.source.trim().is_empty()
            && self.source.len() <= 1024 * 1024
            && !self.source.contains('\0')
            && (1..=64).contains(&self.commands.len())
            && self.commands.iter().all(|id| {
                id.len() <= 64
                    && id.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            })
            && self.commands.iter().collect::<BTreeSet<_>>().len() == self.commands.len()
            && match (&self.mode, &self.command) {
                (Mode::Probe, None) => true,
                (Mode::Invoke, Some(id)) => self.commands.contains(id),
                _ => false,
            }
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ToHost {
    Start(Start),
    Selection {
        #[serde(with = "decimal")]
        revision: u64,
        #[serde(with = "ids")]
        note_ids: Vec<u64>,
    },
    Accepted {},
    Refused {},
}
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum FromHost {
    ReadNotes {},
    Propose(ProposalInput),
    Done {},
    Failed { code: FailureCode },
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProposalInput {
    #[serde(with = "decimal")]
    pub base_revision: u64,
    pub operations: Vec<Operation>,
}
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Operation {
    Transpose {
        #[serde(with = "ids")]
        note_ids: Vec<u64>,
        semitones: i16,
    },
}
impl ProposalInput {
    pub fn validate(&self, revision: u64, ids: &[u64]) -> bool {
        let mut seen = BTreeSet::new();
        self.base_revision == revision
            && (1..=256).contains(&ids.len())
            && (1..=256).contains(&self.operations.len())
            && self.operations.iter().all(
                |Operation::Transpose {
                     note_ids,
                     semitones,
                 }| {
                    matches!(*semitones,-127..=-1|1..=127)
                        && !note_ids.is_empty()
                        && note_ids.len() <= 256 - seen.len()
                        && note_ids
                            .iter()
                            .all(|id| ids.contains(id) && seen.insert(*id))
                },
            )
    }
}
mod decimal {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(number: &u64, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(number)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        let text = String::deserialize(d)?;
        if text.starts_with('+') || text.len() > 1 && text.starts_with('0') {
            return Err(serde::de::Error::custom("noncanonical decimal"));
        }
        text.parse().map_err(serde::de::Error::custom)
    }
}
mod ids {
    use serde::{Deserialize, Deserializer, Serializer};
    #[derive(Deserialize)]
    struct Id(#[serde(with = "super::decimal")] u64);
    pub fn serialize<S: Serializer>(ids: &[u64], s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(ids.iter().map(u64::to_string))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u64>, D::Error> {
        let ids = Vec::<Id>::deserialize(d)?;
        if !(1..=256).contains(&ids.len()) {
            return Err(serde::de::Error::custom("invalid selection size"));
        }
        Ok(ids.into_iter().map(|id| id.0).collect())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Envelope<T> {
    protocol: u8,
    request_id: Uuid,
    #[serde(flatten)]
    message: T,
}
fn valid_id(id: Uuid) -> bool {
    id.get_version_num() == 4 && id.get_variant() == uuid::Variant::RFC4122
}
pub fn encode(id: Uuid, message: &impl Serialize, limit: usize) -> Result<Vec<u8>, WireError> {
    if !valid_id(id) {
        return Err(WireError);
    }
    let mut frame = vec![0; 4];
    serde_json::to_writer(
        &mut frame,
        &Envelope {
            protocol: 1,
            request_id: id,
            message,
        },
    )
    .map_err(|_| WireError)?;
    let n = frame.len() - 4;
    if n > limit || n > START_LIMIT {
        return Err(WireError);
    }
    frame[..4].copy_from_slice(&(n as u32).to_le_bytes());
    Ok(frame)
}
pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<(Uuid, T), WireError> {
    if bytes.len() > START_LIMIT {
        return Err(WireError);
    }
    let envelope: Envelope<T> = serde_json::from_slice(bytes).map_err(|_| WireError)?;
    if envelope.protocol != 1 || !valid_id(envelope.request_id) {
        return Err(WireError);
    }
    Ok((envelope.request_id, envelope.message))
}
pub fn read<R: Read, T: DeserializeOwned>(
    input: &mut R,
    limit: usize,
) -> Result<(Uuid, T), WireError> {
    let mut header = [0; 4];
    input.read_exact(&mut header).map_err(|_| WireError)?;
    let n = u32::from_le_bytes(header) as usize;
    if n > limit || n > START_LIMIT {
        return Err(WireError);
    }
    let mut body = vec![0; n];
    input.read_exact(&mut body).map_err(|_| WireError)?;
    decode(&body)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_extra_or_duplicate_fields() {
        let id = Uuid::new_v4();
        for fields in [
            r#""kind":"done","x":0"#,
            r#""kind":"done","kind":"done"#,
            r#""kind":"done","protocol":1"#,
            r#""kind":"failed","code":"exception","code":"forbidden"#,
            r#""kind":"propose","baseRevision":"1","operations":[{"kind":"transpose","noteIds":["1"],"semitones":1,"semitones":2}]"#,
        ] {
            let body = format!(r#"{{"protocol":1,"requestId":"{id}",{fields}}}"#);
            assert!(decode::<FromHost>(body.as_bytes()).is_err(), "{fields}");
        }
        assert!(decode::<FromHost>(br#"{"protocol":1,"requestId":"00000000-0000-0000-0000-000000000000","kind":"done"}"#).is_err());
    }
    #[test]
    fn bounded_frames_keep_full_precision() {
        let id = Uuid::new_v4();
        let msg = ToHost::Selection {
            revision: u64::MAX,
            note_ids: vec![1 << 54, u64::MAX],
        };
        let frame = encode(id, &msg, LIMIT).unwrap();
        assert_eq!(
            read::<_, ToHost>(&mut frame.as_slice(), LIMIT).unwrap(),
            (id, msg)
        );
        assert!(read::<_, ToHost>(&mut &frame[..frame.len() - 1], LIMIT).is_err());
        assert!(read::<_, ToHost>(&mut frame.as_slice(), 4).is_err());
        for value in ["+1", "01", "18446744073709551616", "-1"] {
            let body = format!(
                r#"{{"protocol":1,"requestId":"{id}","kind":"selection","revision":"1","noteIds":["{value}"]}}"#
            );
            assert!(decode::<ToHost>(body.as_bytes()).is_err());
        }
    }
    #[test]
    fn proposal_cannot_escape_selection() {
        let op = |note_ids, semitones| Operation::Transpose {
            note_ids,
            semitones,
        };
        for operations in [
            vec![],
            vec![op(vec![2], 12)],
            vec![op(vec![1], 0)],
            vec![op(vec![1], 128)],
            vec![op(vec![1], 12), op(vec![1], -12)],
        ] {
            assert!(
                !ProposalInput {
                    base_revision: 5,
                    operations
                }
                .validate(5, &[1])
            );
        }
    }
}
