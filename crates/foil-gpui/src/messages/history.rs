use std::borrow::Cow;

use foil_project::{
    history::{Edit, Switch},
    review::Status,
    session::{Channel, ChannelId, ClipId, Param, Session},
};

fn channel_name(session: &Session, id: ChannelId) -> Cow<'_, str> {
    session
        .channel(id)
        .or_else(|| {
            session
                .history()
                .future()
                .iter()
                .find_map(|edit| match edit {
                    Edit::Import(delta) => {
                        delta.channels().iter().find(|channel| channel.id() == id)
                    }
                    _ => None,
                })
        })
        .map_or_else(
            || Cow::Owned(format!("{id:?}")),
            |channel| Cow::Borrowed(channel.name()),
        )
}

fn clip_name(session: &Session, id: ClipId) -> Cow<'_, str> {
    session
        .clip(id)
        .or_else(|| {
            session
                .history()
                .future()
                .iter()
                .find_map(|edit| match edit {
                    Edit::Import(delta) => delta.clips().iter().find(|clip| clip.id() == id),
                    _ => None,
                })
        })
        .map_or_else(
            || Cow::Owned(format!("{id:?}")),
            |clip| Cow::Borrowed(clip.name()),
        )
}

pub(crate) fn description(session: &Session, edit: &Edit) -> String {
    let name = |id| channel_name(session, id);
    match edit {
        Edit::Value { param, after, .. } => match *param {
            Param::Gain(id) => format!("{} gain · {after:.1} dB", name(id)),
            Param::Pan(id) => format!("{} pan · {after:.0}", name(id)),
            Param::Send(id, to) => format!("{} → {} · {after:.1} dB", name(id), name(to)),
            Param::Velocity(clip) => format!("{} velocity · {after:.0}%", clip_name(session, clip)),
            Param::ClipGain(clip) => {
                format!("{} clip gain · {after:.1} dB", clip_name(session, clip))
            }
        },
        Edit::Toggle { switch, before } => {
            let state = if *before { "off" } else { "on" };
            match *switch {
                Switch::Mute(id) => format!("{} mute {state}", name(id)),
                Switch::Solo(id) => format!("{} solo {state}", name(id)),
                Switch::Bypass(id, device) => {
                    format!("{} {} bypass {state}", name(id), device.name())
                }
            }
        }
        Edit::Batch { status, changes } => {
            let verb = if *status == Status::Applied {
                "Apply"
            } else {
                "Discard"
            };
            let names: Vec<_> = changes
                .iter()
                .flatten()
                .map(|change| name(change.proposal().channel))
                .collect();
            format!("{verb} {} EQ", names.join(" + "))
        }
        Edit::Import(delta) => {
            let clips = delta.clips();
            let Some(first) = clips.first() else {
                return "Import WAV".into();
            };
            let destination = delta.channels().first().map(Channel::name);
            if clips.len() == 1 {
                format!("Import {}", first.name())
            } else if let Some(track) = destination.filter(|_| delta.channels().len() == 1) {
                format!("Import {} WAV files · {track}", clips.len())
            } else {
                format!("Import {} + {} more", first.name(), clips.len() - 1)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{path::Path, time::SystemTime};

    use foil_project::{
        session::{Command, ImportBatch, PcmFormat, Placement, SourceInfo},
        time::Time,
    };

    use super::*;

    #[test]
    fn undone_import_and_its_edits_keep_their_display_name() {
        let mut session = Session::empty();
        let root = Path::new(if cfg!(windows) { "C:\\" } else { "/" });
        let source = SourceInfo::new(
            root.join("밤의 편지.wav"),
            46,
            SystemTime::UNIX_EPOCH,
            48_000,
            1,
            1,
            PcmFormat::I16,
        );
        session
            .execute(Command::Import(ImportBatch::new(
                session.origin(),
                session.revision(),
                vec![source],
                Time::ZERO,
                Placement::Sequence { target: None },
            )))
            .unwrap();
        let clip = &session.clips()[0];
        let clip_gain = clip.param();
        let track_gain = Param::Gain(clip.channel());
        session.execute(Command::Set(track_gain, -4.)).unwrap();
        session.execute(Command::Set(clip_gain, -6.)).unwrap();
        for _ in 0..3 {
            session.execute(Command::Undo).unwrap();
        }
        let labels: Vec<_> = session
            .history()
            .future()
            .iter()
            .map(|edit| description(&session, edit))
            .collect();
        assert_eq!(
            labels,
            [
                "Import 밤의 편지",
                "밤의 편지 gain · -4.0 dB",
                "밤의 편지 clip gain · -6.0 dB"
            ]
        );
    }
}
