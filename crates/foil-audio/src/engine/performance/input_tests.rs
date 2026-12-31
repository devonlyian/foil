//! Live borrows the output and microphone. The project's input setup has to survive it.

use foil_project::session::{
    Command, Session,
    live::{TalkPreset, VocalPreset},
};

use super::*;
use crate::{
    BufferChoice, InputRoute, TrackInput,
    live::{LiveCommand, PreparedTalk},
    plugin::Cancellation,
};

const RATE: u32 = 48_000;
const BLOCK: usize = 128;

#[test]
fn live_keeps_the_project_input_setup_and_leaving_does_not_reopen_it() {
    let (mut engine, mut device) = AudioEngine::with_manual_output(RATE).unwrap();
    let mut project = Session::empty();
    project.execute(Command::AddAudioTrack).unwrap();
    engine.set_project(&project).unwrap();
    let track = project
        .channels()
        .iter()
        .find(|channel| channel.id().is_source())
        .unwrap()
        .id();
    let status = engine.poll();
    let input = InputChoice::new(
        status.input_catalog.devices[0].id.clone(),
        1,
        BufferChoice::Fixed(BLOCK as u32),
    );
    let output = OutputChoice {
        id: status.catalog.devices[0].id.clone(),
        rate_hz: RATE,
        buffer: BufferChoice::Fixed(BLOCK as u32),
    };
    // Monitoring switched off the way Panic and the mixer do it: the setup still says
    // "monitored", which is the case most likely to reconnect by mistake.
    let setup = InputSetup::new(
        input.clone(),
        vec![TrackInput::new(track, InputRoute::Mono(0), true, true)],
        0,
    );
    engine.set_input(Some(setup.clone())).unwrap();
    device.pump();
    assert!(engine.poll().monitoring);
    engine.disable_monitor(track);
    device.pump();
    assert!(!engine.poll().monitoring);

    let preset = VocalPreset::Talk(TalkPreset::new(Vec::new(), 0.0).unwrap());
    let talk = PreparedTalk::prepare(&preset, RATE, BLOCK, true, &Cancellation::default()).unwrap();
    let mut live = engine.enter_live(output, talk).unwrap();
    device.pump();
    let before_mic = device.input_starts();
    live.submit(LiveCommand::SetMic(Some((
        input.clone(),
        InputRoute::Mono(0),
    ))))
    .unwrap();
    device.pump();
    assert_eq!(device.input_starts(), before_mic + 1);

    let starts = (device.input_starts(), device.output_starts());
    engine.leave_live();
    device.pump();
    device.pump();
    let status = engine.poll();
    assert_eq!(engine.client.request.input.as_deref(), Some(&setup));
    assert_eq!(status.selected_input, Some(input));
    assert!(status.actual_input.is_none());
    assert!(!status.monitoring);
    assert_eq!((device.input_starts(), device.output_starts()), starts);
}
