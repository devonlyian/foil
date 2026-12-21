use super::*;
use crate::routing::{Graph, Processing, RenderError, RoutingPlan, Send, TransportClock};
use foil_project::session::routing::SEND_SILENCE_DB;

pub(super) struct RoutingCoefficients {
    track: Box<[[AtomicU32; 5]]>,
    sends: Box<[[AtomicU32; 7]]>,
    returns: Box<[[AtomicU32; 2]]>,
}

impl RoutingCoefficients {
    pub fn new(mix: &MixState) -> Self {
        let result = Self {
            track: (0..if mix.routing.is_empty() {
                0
            } else {
                mix.tracks.len()
            })
                .map(|_| array::from_fn(|_| AtomicU32::default()))
                .collect(),
            sends: mix
                .routing
                .sends
                .iter()
                .map(|_| array::from_fn(|_| AtomicU32::default()))
                .collect(),
            returns: mix
                .routing
                .returns
                .iter()
                .map(|_| array::from_fn(|_| AtomicU32::default()))
                .collect(),
        };
        result.write(mix, None);
        result
    }

    pub fn write(&self, mix: &MixState, live: Option<(MixSlot, f32)>) {
        for (slot, &track) in mix.tracks.iter().take(self.track.len()).enumerate() {
            self.write_track(slot, effective_track(track, slot, live));
        }
        for (slot, send) in mix.routing.sends.iter().enumerate() {
            self.write_send(slot, *send, live);
        }
        for (slot, bus) in mix.routing.returns.iter().enumerate() {
            self.write_return(slot, bus.mix, live);
        }
    }

    pub fn write_track(&self, slot: usize, mut track: TrackMix) {
        if let Some(coeffs) = self.track.get(slot) {
            let linear = if track.audible {
                gain(track.gain_db)
            } else {
                0.
            };
            track.gain_db = 0.;
            let [a, b, c, d] = track_coeffs(track);
            store(coeffs, [a, b, c, d, linear]);
        }
    }

    pub fn publish(
        &self,
        previous: &MixState,
        previous_live: Option<(MixSlot, f32)>,
        next: &MixState,
        live: Option<(MixSlot, f32)>,
    ) {
        let override_changed = |slot, predicate: fn(MixSlot, usize) -> bool| {
            previous_live != live
                && previous_live
                    .into_iter()
                    .chain(live)
                    .any(|(id, _)| predicate(id, slot))
        };
        for (slot, (old, new)) in previous
            .routing
            .sends
            .iter()
            .zip(&next.routing.sends)
            .enumerate()
        {
            if old != new
                || override_changed(
                    slot,
                    |id, slot| matches!(id, MixSlot::SendLevel(i) | MixSlot::SendPan(i) if i == slot),
                )
            {
                self.write_send(slot, *new, live);
            }
        }
        for (slot, (old, new)) in previous
            .routing
            .returns
            .iter()
            .zip(&next.routing.returns)
            .enumerate()
        {
            if old.mix != new.mix
                || override_changed(
                    slot,
                    |id, slot| matches!(id, MixSlot::ReturnGain(i) | MixSlot::ReturnPan(i) if i == slot),
                )
            {
                self.write_return(slot, new.mix, live);
            }
        }
    }

    pub fn write_send(&self, slot: usize, mut send: Send, live: Option<(MixSlot, f32)>) {
        match live {
            Some((MixSlot::SendLevel(i), level)) if i == slot => send.level_db = level,
            Some((MixSlot::SendPan(i), pan)) if i == slot => send.pan = pan,
            _ => {}
        }
        let level = if send.enabled && send.level_db > SEND_SILENCE_DB {
            gain(send.level_db)
        } else {
            0.
        };
        let [a, b, c, d] = track_coeffs(TrackMix {
            gain_db: 0.,
            pan_percent: send.pan,
            audible: true,
        });
        store(
            &self.sends[slot],
            [
                level,
                a,
                b,
                c,
                d,
                f32::from(u8::from(send.pre)),
                f32::from(u8::from(send.locked)),
            ],
        );
    }

    pub fn write_return(&self, slot: usize, mut track: TrackMix, live: Option<(MixSlot, f32)>) {
        match live {
            Some((MixSlot::ReturnGain(i), db)) if i == slot => track.gain_db = db,
            Some((MixSlot::ReturnPan(i), pan)) if i == slot => track.pan_percent = pan,
            _ => {}
        }
        let [l, r, ..] = track_coeffs(track);
        store(&self.returns[slot], [l, r]);
    }
}

#[derive(Default)]
struct SendRamp {
    target: [f32; 7],
    ramp: Ramp<5>,
    pre: bool,
    locked: bool,
}

impl SendRamp {
    fn signal(
        &mut self,
        audible: bool,
        stereo: [f32; 2],
        mono: [f32; 2],
        post: [f32; 2],
        [a, b, c, d, fader]: [f32; 5],
    ) -> [f32; 2] {
        let [gain, l, r, x, y] = self.ramp.next();
        if !audible || gain == 0. {
            [0.; 2]
        } else if self.locked {
            scaled(
                if self.pre {
                    pan(stereo, mono, [a, b, c, d])
                } else {
                    post
                },
                gain,
            )
        } else {
            scaled(
                pan(stereo, mono, [l, r, x, y]),
                if self.pre { gain } else { gain * fader },
            )
        }
    }
}

struct PathRamp<const N: usize> {
    target: [f32; N],
    ramp: Ramp<N>,
}

impl<const N: usize> Default for PathRamp<N> {
    fn default() -> Self {
        Self {
            target: [0.; N],
            ramp: Ramp::default(),
        }
    }
}

pub(crate) struct RoutedMix {
    graph: Box<Graph>,
    pre: Vec<PathRamp<5>>,
    sends: Vec<SendRamp>,
    returns: Vec<PathRamp<2>>,
    sequence: Option<u64>,
}

impl RoutedMix {
    pub fn prepare(
        plan: &RoutingPlan,
        processing: Processing,
        cancel: &crate::au::Cancellation,
    ) -> Result<Option<Box<Self>>, String> {
        let Some(graph) = Graph::prepare(plan, processing, cancel)? else {
            return Ok(None);
        };
        Ok(Some(Box::new(Self {
            graph,
            pre: (0..plan.sources.len())
                .map(|_| PathRamp::default())
                .collect(),
            sends: (0..plan.sends.len()).map(|_| SendRamp::default()).collect(),
            returns: (0..plan.returns.len())
                .map(|_| PathRamp::default())
                .collect(),
            sequence: None,
        })))
    }

    pub fn latency(&self) -> u64 {
        self.graph.latency
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn pump(&mut self) -> bool {
        self.graph.pump()
    }

    pub fn faults(&self) -> impl Iterator<Item = std::sync::Arc<crate::routing::Fault>> + '_ {
        self.graph.faults()
    }

    pub fn reset(&mut self) {
        self.sequence = None;
        self.graph.reset();
    }

    fn sync(&mut self, controls: &ChannelCoefficients, ramp_frames: u32, expected: u64) -> bool {
        if self.sequence == Some(expected) {
            return true;
        }
        let frames = if self.sequence.is_some() {
            ramp_frames
        } else {
            0
        };
        for (path, coeffs) in self.pre.iter_mut().zip(&controls.routing.track) {
            path.target = load(coeffs);
        }
        for (path, coeffs) in self.returns.iter_mut().zip(&controls.routing.returns) {
            path.target = load(coeffs);
        }
        for (path, coeffs) in self.sends.iter_mut().zip(&controls.routing.sends) {
            path.target = load(coeffs);
        }
        if expected != controls.sequence.load(SeqCst) {
            return self.sequence.is_some();
        }
        for path in &mut self.pre {
            path.ramp.retarget(path.target, frames);
        }
        for path in &mut self.returns {
            path.ramp.retarget(path.target, frames);
        }
        for path in &mut self.sends {
            let [gain, a, b, c, d, pre, locked] = path.target;
            path.ramp.retarget([gain, a, b, c, d], frames);
            path.pre = pre != 0.;
            path.locked = locked != 0.;
        }
        self.sequence = Some(expected);
        true
    }

    pub(super) fn mix(
        &mut self,
        mixing: &mut Mixing,
        block: MixBlock<'_>,
        mixed: &mut [[f32; 2]],
        meters: &mut MeterFrame,
    ) -> Result<bool, RenderError> {
        mixing.sync(block.controls);
        let Some(sequence) = mixing.sequence else {
            return Ok(false);
        };
        if !self.sync(&block.controls.channels, mixing.ramp_frames, sequence) {
            return Ok(false);
        }
        let timeline = block
            .page
            .map_or(block.position, |(page, offset)| page.position(offset));
        let first = self.graph.frame.unwrap_or(timeline);
        let clock = TransportClock {
            sample: first,
            timeline,
            rate_hz: self.graph.rate_hz,
            bpm: block.bpm,
            moving: block.page.is_some() || block.recording,
            recording: block.recording,
            cycle: block.page.and_then(|(page, _)| {
                page.transport_loop
                    .as_ref()
                    .map(|range| [range.start, range.end])
            }),
        };
        let len = mixed.len();
        mixed.fill([0.; 2]);
        for bus in &mut self.graph.returns {
            bus.samples[..len].fill([0.; 2]);
        }
        for (slot, path) in self.graph.sources.iter_mut().enumerate() {
            let track = &mut mixing.tracks[slot];
            let mut stereo = [[0.; 2]; BLOCK_FRAMES];
            let mut mono = [[0.; 2]; BLOCK_FRAMES];
            clip_input(
                track,
                &block,
                slot,
                &mut stereo[..len],
                &mut mono[..len],
                mixing.ramp_frames,
            );
            if let Some(audio) = block.live.as_ref().and_then(|live| live.track(slot)) {
                for frame in 0..len {
                    let (input, is_mono) = audio.input(frame);
                    add(
                        if is_mono {
                            &mut mono[frame]
                        } else {
                            &mut stereo[frame]
                        },
                        input,
                    );
                }
            }
            if let Some((_, samples)) = block.midi.filter(|(index, _)| *index == slot) {
                for (mono, &sample) in mono.iter_mut().zip(samples) {
                    add(mono, [sample; 2]);
                }
            }
            // A muted source cannot excite a plug-in; its existing tail still advances.
            let audible = self.pre[slot].ramp.target[4] != 0.;
            let mut wet = [true; BLOCK_FRAMES];
            if path.chain.is_active() {
                for (stereo, mono) in stereo[..len].iter_mut().zip(&mut mono[..len]) {
                    if audible {
                        add(stereo, scaled(*mono, std::f32::consts::FRAC_1_SQRT_2));
                        *mono = path.mono_fallback.tick(*mono);
                    } else {
                        *stereo = [0.; 2];
                        *mono = path.mono_fallback.tick([0.; 2]);
                    }
                }
                path.chain
                    .process(clock, &mut stereo[..len], false, Some(&mut wet[..len]))?;
                for (stereo, (mono, &wet)) in
                    stereo[..len].iter_mut().zip(mono.iter_mut().zip(&wet))
                {
                    if wet {
                        *mono = [0.; 2];
                    } else {
                        add(stereo, scaled(*mono, -std::f32::consts::FRAC_1_SQRT_2));
                    }
                }
            }
            let mut automation =
                FaderCursor::new(&block, slot, mixing.rate_hz, path.chain.latency_frames());
            let pre = &mut self.pre[slot].ramp;
            if path.sends.is_empty() {
                pre.advance(len as u32);
            }
            for frame in 0..len {
                let stereo = stereo[frame];
                let mono = mono[frame];
                let (post, [l, r, x, y], gain) = automation.next(frame, track.fader.next());
                let post = pan(stereo, mono, post);
                meters.readings[slot].sample(post, meters.serial);
                add(&mut mixed[frame], path.dry.tick(post));
                if path.sends.is_empty() {
                    continue;
                }
                let [a, b, c, d, fader] = pre.next();
                let pre = [a * l, b * r, c * x, d * y, fader * gain];
                for send_index in path.sends.clone() {
                    let signal = self.sends[send_index].signal(audible, stereo, mono, post, pre);
                    let send = &mut self.graph.sends[send_index];
                    add(
                        &mut self.graph.returns[send.target].samples[frame],
                        send.delay.tick(signal),
                    );
                }
            }
        }
        for (slot, bus) in self.graph.returns.iter_mut().enumerate() {
            let buffer = &mut bus.samples[..len];
            bus.chain.process(clock, buffer, true, None)?;
            for (frame, &input) in buffer.iter().enumerate() {
                let [l, r] = self.returns[slot].ramp.next();
                let signal = [input[0] * l, input[1] * r];
                meters.returns[slot].sample(signal, meters.serial);
                add(&mut mixed[frame], bus.delay.tick(signal));
            }
        }
        self.graph.master.process(clock, mixed, false, None)?;
        let master = &mut meters.readings[meters.track_count];
        for (frame, sample) in mixed.iter_mut().enumerate() {
            let [l, r] = mixing.master.next();
            master.sample([sample[0] * l, sample[1] * r], meters.serial);
            let click = block.click.map_or(0., |click| click[frame]);
            *sample = [(sample[0] + click) * l, (sample[1] + click) * r];
        }
        self.graph.frame = Some(first + len as u64);
        Ok(true)
    }
}

fn clip_input(
    track: &mut TrackRamps,
    block: &MixBlock<'_>,
    slot: usize,
    stereo: &mut [[f32; 2]],
    mono: &mut [[f32; 2]],
    ramp: u32,
) {
    let Some((page, offset)) = block
        .page
        .filter(|_| !MonitorMask::contains(block.suppressed, slot))
    else {
        track.clear_clips();
        return;
    };
    let end = offset + stereo.len();
    let spans = &page.spans[page.span_starts[slot]..page.span_starts[slot + 1]];
    let first = spans.partition_point(|span| span.end <= offset);
    let input = &page.samples[slot * PAGE_FRAMES..][..PAGE_FRAMES];
    let mut at = offset;
    for span in spans[first..].iter().take_while(|span| span.start < end) {
        let a = span.start.max(offset);
        let b = span.end.min(end);
        if at != a {
            track.clear_clips();
        }
        track.retarget_clips(
            span.clip_slot,
            span.auxiliary.map(|aux| aux.clip_slot),
            block.controls,
            ramp,
        );
        for frame in a..b {
            let main = scaled(input[frame], track.clips[0].gain.next()[0]);
            add(
                if span.mono {
                    &mut mono[frame - offset]
                } else {
                    &mut stereo[frame - offset]
                },
                main,
            );
            if let Some(aux) = span.auxiliary {
                let input = page.auxiliary_samples[aux.offset + frame - span.start];
                let peer = scaled(input, track.clips[1].gain.next()[0]);
                add(
                    if aux.mono {
                        &mut mono[frame - offset]
                    } else {
                        &mut stereo[frame - offset]
                    },
                    peer,
                );
            }
        }
        at = b;
    }
    if at != end {
        track.clear_clips();
    }
}

fn scaled(input: [f32; 2], gain: f32) -> [f32; 2] {
    [input[0] * gain, input[1] * gain]
}
fn add(to: &mut [f32; 2], input: [f32; 2]) {
    to[0] += input[0];
    to[1] += input[1];
}
fn pan(stereo: [f32; 2], mono: [f32; 2], [a, b, c, d]: TrackCoeffs) -> [f32; 2] {
    [stereo[0] * a + mono[0] * c, stereo[1] * b + mono[1] * d]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automation_send_taps_use_only_the_selected_axes() {
        let stereo = [8., 16.];
        let mono = [4., 8.];
        // Pan has produced [5, 16] before the source's 1/8 gain.
        let pre = [0.5, 0.75, 0.25, 0.5, 0.125];
        let post = [0.625, 2.];
        // An unlocked send's own pan produces [2, 10]. Its first level step is 1/4.
        for (pre_fader, locked, expected) in [
            (true, true, [1.25, 4.]),
            (false, true, [0.15625, 0.5]),
            (true, false, [0.5, 2.5]),
            (false, false, [0.0625, 0.3125]),
        ] {
            let mut send = SendRamp {
                pre: pre_fader,
                locked,
                ..Default::default()
            };
            send.ramp.retarget([0., 0.125, 0.5, 0.25, 0.25], 0);
            send.ramp.retarget([0.5, 0.125, 0.5, 0.25, 0.25], 2);
            assert_eq!(send.signal(true, stereo, mono, post, pre), expected);
            assert_eq!(send.signal(false, stereo, mono, post, pre), [0.; 2]);
        }
    }
}
