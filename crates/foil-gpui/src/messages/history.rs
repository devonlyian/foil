use std::borrow::Cow;

use foil_project::{
    history::{Edit, Switch},
    review::Status,
    session::{Channel, ChannelId, ClipId, Param, Session, editing::ClipAction},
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
                    Edit::AddAudioTrack(channel) if channel.id() == id => Some(channel.as_ref()),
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
            let history = session.history();
            history
                .past()
                .iter()
                .rev()
                .chain(history.future())
                .find_map(|edit| match edit {
                    Edit::Import(delta) => delta.clips().iter().find(|clip| clip.id() == id),
                    edit => {
                        let delta = match edit {
                            Edit::Clips(delta) => delta.as_ref(),
                            Edit::RecordPass(delta) | Edit::Comp(delta) => delta.clips()?,
                            _ => return None,
                        };
                        delta
                            .before()
                            .iter()
                            .chain(delta.after())
                            .find_map(|(clip, _)| (clip.id() == id).then_some(clip))
                    }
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
        Edit::AddAudioTrack(channel) => format!("Add audio track · {}", channel.name()),
        Edit::RecordPass(delta) | Edit::Comp(delta) => {
            let verb = if matches!(edit, Edit::RecordPass(_)) {
                clip_action(ClipAction::Record)
            } else {
                clip_action(ClipAction::Comp)
            };
            let tracks = delta
                .tracks()
                .iter()
                .map(|&id| name(id))
                .collect::<Vec<_>>();
            format!("{verb} · {}", tracks.join(" + "))
        }
        Edit::Clips(delta) => {
            use std::fmt::Write;
            let verb = clip_action(delta.action());
            let ids = if matches!(delta.action(), ClipAction::Paste) {
                delta.result_ids()
            } else {
                delta.input_ids()
            };
            let mut label = verb.to_owned();
            if let Some((id, others)) = ids.split_first() {
                write!(label, " {}", clip_name(session, *id)).unwrap();
                if !others.is_empty() {
                    write!(label, " + {} more", others.len()).unwrap();
                }
            }
            if delta.replacement_count() > 0 {
                write!(label, " · Replaced {}", delta.replacement_count()).unwrap();
            }
            label
        }
        Edit::Relink(delta) => {
            use foil_project::session::media::RelinkAction;
            let verb = match delta.action() {
                RelinkAction::Locate => "Locate",
                RelinkAction::Collect => "Collect",
            };
            match delta.changes() {
                [(before, _)] => format!(
                    "{verb} {}",
                    crate::messages::import::file_name(before.fingerprint().path())
                ),
                changes => format!("{verb} {} files", changes.len()),
            }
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

fn clip_action(action: ClipAction) -> &'static str {
    match action {
        ClipAction::Move => "Move",
        ClipAction::Trim => "Trim",
        ClipAction::Split => "Split",
        ClipAction::SplitRange => "Split range",
        ClipAction::Duplicate => "Duplicate",
        ClipAction::Paste => "Paste",
        ClipAction::Delete => "Delete",
        ClipAction::Record => "Record take",
        ClipAction::Comp => "Comp take",
    }
}

#[cfg(test)]
mod tests {
    use std::{path::Path, time::SystemTime};

    use foil_project::{
        session::{
            Command, CompSelection, ImportBatch, PcmFormat, Placement, RecordedPass, RecordedTrack,
            SourceInfo,
        },
        time::Time,
    };

    use super::*;

    fn imported() -> Session {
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
        session
    }

    #[test]
    fn replacement_and_deleted_clip_history_keep_names() {
        use foil_project::session::editing::{ClipEdit, Operation, Selection};
        let mut session = imported();
        let clip = &session.clips()[0];
        let track = clip.channel();
        let selection = Selection::Clips(vec![clip.id()]);
        let content = session.copy_clips(&selection).unwrap();
        session.execute(Command::Set(clip.param(), -3.)).unwrap();
        let paste = ClipEdit::new(
            &session,
            Operation::Paste {
                content: content.into(),
                at: Time::ZERO,
                track,
            },
        );
        session.execute(Command::EditClips(paste)).unwrap();
        let delete = ClipEdit::new(
            &session,
            Operation::Delete(Selection::Clips(vec![session.clips()[0].id()])),
        );
        session.execute(Command::EditClips(delete)).unwrap();
        let past = session.history().past();
        assert_eq!(
            description(&session, &past[1]),
            "밤의 편지 clip gain · -3.0 dB"
        );
        assert_eq!(
            description(&session, &past[2]),
            "Paste 밤의 편지 (2) · Replaced 1"
        );
        assert_eq!(description(&session, &past[3]), "Delete 밤의 편지 (2)");
    }

    #[test]
    fn undone_recording_and_comp_keep_track_and_clip_names() {
        let mut session = Session::empty();
        session.execute(Command::AddAudioTrack).unwrap();
        let track = session.channels()[0].id();
        let root = Path::new(if cfg!(windows) { "C:\\" } else { "/" });
        let end = Time::from_frames(1, 48_000).unwrap();
        for (name, active) in [("a.wav", true), ("b.wav", false)] {
            let sample = SourceInfo::new(
                root.join(name),
                62,
                SystemTime::UNIX_EPOCH,
                48_000,
                1,
                1,
                PcmFormat::F32,
            );
            session
                .execute(Command::RecordPass(
                    RecordedPass::new(
                        session.origin(),
                        session.revision(),
                        Time::ZERO..end,
                        vec![RecordedTrack::new(track, sample, Time::ZERO)],
                    )
                    .with_activation(active),
                ))
                .unwrap();
        }
        let select = CompSelection::new(&session, session.takes()[1].id(), Time::ZERO..end);
        session.execute(Command::Comp(select)).unwrap();
        let clip = &session.clips()[0];
        let name = clip.name().to_owned();
        session.execute(Command::Set(clip.param(), -3.)).unwrap();
        for _ in 0..5 {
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
                "Add audio track · Audio 1",
                "Record take · Audio 1",
                "Record take · Audio 1",
                "Comp take · Audio 1",
                &format!("{name} clip gain · -3.0 dB"),
            ]
        );
    }

    #[test]
    fn undone_import_and_its_edits_keep_their_display_name() {
        let mut session = imported();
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
