use super::*;
use crate::{
    AuditionPair, AuditionRate, AuditionSide, AuditionState, AuditionStatus, audition::AuditionRead,
};

pub(super) struct AuditionRequest {
    // Taken on the control thread and handed to the disk cursor once. The client
    // keeps only the transport intent, not the playing file handles after that.
    pair: Mutex<Option<AuditionPair>>,
    config: OutputConfig,
    looping: bool,
    resume_playing: bool,
}

fn output(request: &Request, status: &EngineStatus) -> Result<OutputConfig, AudioError> {
    if let Some(actual) = &status.actual
        && request
            .output
            .as_deref()
            .is_none_or(|choice| choice == &actual.choice)
        && resolve_output(&status.catalog, &actual.choice).is_ok()
    {
        return Ok(actual.clone());
    }
    if let Some(selected) = request.output.as_deref().or(status.selected.as_ref())
        && let Ok(config) = resolve_output(&status.catalog, selected)
    {
        return Ok(config);
    }
    let choice = default_output(&status.catalog)?;
    Ok(resolve_output(&status.catalog, &choice)?)
}

pub(super) fn status(
    request: &Request,
    signals: &Signals,
    failure: Option<Arc<str>>,
) -> Option<AuditionStatus> {
    request.audition.as_ref()?;
    let epoch = request.epoch;
    let (current, gate) = signals.state();
    if current != epoch {
        return None;
    }
    let position = signals.position(epoch);
    let state = if signals.panic.load(Acquire) || signals.shutdown.load(Acquire) {
        AuditionState::Stopped
    } else if gate == Gate::Fault || signals.audition_fault.load(Acquire) == epoch {
        AuditionState::Fault
    } else {
        match gate {
            Gate::Stopped => AuditionState::Stopped,
            Gate::Running if position.is_some() => AuditionState::Playing,
            Gate::Ended => AuditionState::Ended,
            _ => AuditionState::Buffering,
        }
    };
    Some(AuditionStatus {
        generation: epoch,
        state,
        offset_frames: position.map_or(0, |(frame, _)| frame),
        side: if signals.audition_b.load(Acquire) {
            AuditionSide::B
        } else {
            AuditionSide::A
        },
        heard_b: signals.audition_heard_b.load(Acquire) == epoch,
        failure: (state == AuditionState::Fault).then_some(failure).flatten(),
    })
}

impl AudioEngine {
    /// Rate to use for the next comparison. An analysis-only result can be measured
    /// at 48 kHz but cannot be heard until a supported output is available.
    pub fn audition_rate(&self) -> AuditionRate {
        let latest = self
            .client
            .latest
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let request = &self.client.request;
        output(request, &latest).map_or(
            AuditionRate {
                rate_hz: 48_000,
                analysis_only: true,
            },
            |config| AuditionRate {
                rate_hz: config.choice.rate_hz,
                analysis_only: request
                    .output
                    .as_deref()
                    .is_some_and(|chosen| chosen != &config.choice),
            },
        )
    }

    /// Starts listening on the existing output, saving the normal transport until Close.
    pub fn start_audition(&mut self, pair: AuditionPair, looping: bool) -> Result<(), AudioError> {
        self.require_no_live()?;
        self.require_no_recording()?;
        let client = &mut self.client;
        let signals = &client.signals;
        if signals.panic.load(Acquire) {
            return Err(AudioError::PanicLatched);
        }
        if signals.shutdown.load(Acquire) {
            return Err(AudioError::Plan("The audio output is closing."));
        }
        if client.request.effective_midi().is_some() {
            return Err(AudioError::Plan(
                "Turn off live MIDI input before comparing.",
            ));
        }
        if signals.output_generation.load(Acquire) != client.request.output_generation {
            return Err(AudioError::Plan(
                "Wait for the audio output change before comparing.",
            ));
        }
        let latest = client.latest.lock().unwrap_or_else(|err| err.into_inner());
        if signals.monitor_mask.load() != [0; 2] || latest.monitoring {
            return Err(AudioError::Plan(
                "Turn off input monitoring before comparing.",
            ));
        }
        // Never route Listen to a different, potentially public output just
        // because the user's selected device disappeared during rendering.
        let config = match client.request.output.as_deref() {
            Some(choice) => resolve_output(&latest.catalog, choice)?,
            None => output(&client.request, &latest)?,
        };
        drop(latest);
        if pair.rate_hz() != config.choice.rate_hz {
            return Err(AudioError::Plan(
                "The output rate changed. Render the comparison again.",
            ));
        }
        let (anchor, gate) = client.close_for_change();
        let resume_playing = client.request.audition.as_ref().map_or(
            client.request.playing && is_prereading(gate),
            |old| {
                old.resume_playing
                    && gate != Gate::Fault
                    && signals.audition_fault.load(Acquire) != client.request.epoch
            },
        );
        signals.audition_b.store(false, Release);
        client.cancel_preview();
        client.request.audition = Some(Arc::new(AuditionRequest {
            pair: Mutex::new(Some(pair)),
            config,
            looping,
            resume_playing,
        }));
        client.change(anchor, false);
        self.publish();
        Ok(())
    }

    pub fn select_audition(&self, side: AuditionSide) {
        if self.client.request.audition.is_some() {
            self.client
                .signals
                .audition_b
                .store(side == AuditionSide::B, Release);
            self.mailbox.wake();
        }
    }

    /// Closes the audition normally and restores the previously saved play intent.
    /// Transport Stop, Panic, output failure and project replacement never resume it.
    pub fn stop_audition(&mut self) {
        let client = &mut self.client;
        if let Some(audition) = &client.request.audition {
            let (anchor, gate) = client.close_for_change();
            let playing = audition.resume_playing
                && gate != Gate::Fault
                && client.signals.audition_fault.load(Acquire) != client.request.epoch
                && !client.signals.shutdown.load(Acquire);
            client.request.audition = None;
            client.change(anchor, playing);
            self.publish();
        }
    }

    pub(super) fn require_audition_closed(&self) -> Result<(), AudioError> {
        if self.client.request.audition.is_some() {
            return Err(AudioError::Plan(
                "Close the comparison before changing live input or recording.",
            ));
        }
        Ok(())
    }
}

impl<B: OutputBackend + InputBackend> Control<B> {
    pub(super) fn start_audition(
        &mut self,
        request: &Request,
        audition: &AuditionRequest,
    ) -> Result<(), String> {
        let Some(pair) = audition
            .pair
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .take()
        else {
            return Ok(());
        };
        if !self.signals.can_read(request.epoch) {
            self.disk.publish(|update| update.request = Some(None));
            return Ok(());
        }
        let config = resolve_output(&self.status.catalog, &audition.config.choice)
            .map_err(|error| error.to_string())?;
        let read = DiskRead::Audition(AuditionRead::new(request.epoch, pair, audition.looping));
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.config == config)
        {
            self.disk
                .publish(|update| update.request = Some(Some(read)));
            return Ok(());
        }
        self.close_stream();
        self.open_stream(request, request.plan.clone(), config, None, Some(read))
    }
}
