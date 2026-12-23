//! Which bands the FIR leaves to the dynamic equalizer behind it.
//!
//! A band that starts or stops moving changes sides, but the FIR only follows once it has been
//! redesigned. Until the new FIR is faded in, the dynamic equalizer matching the old one keeps
//! running and a second one, matching the new FIR, runs beside it to be faded in together.

use super::super::{BANDS, Band, DynamicEqualizer, Dynamics};

/// Sets of bands are bit masks. The dynamic equalizer that is heard belongs to the caller.
pub(super) struct Branches {
    bands: [Option<Band>; BANDS],
    dynamics: [Dynamics; BANDS],
    /// What each band last moved as, for an old FIR that still leaves out a removed band.
    held: [Option<Band>; BANDS],
    /// The bands that move now.
    moving: u32,
    /// The bands the FIR being heard leaves to the caller's equalizer.
    heard: u32,
    /// The same for the FIR that follows it, which `incoming` matches while the two differ.
    next: u32,
    incoming: DynamicEqualizer,
}

impl Branches {
    pub(super) fn new(
        rate_hz: u32,
        bands: [Option<Band>; BANDS],
        dynamics: [Dynamics; BANDS],
        equalizer: &mut DynamicEqualizer,
    ) -> Self {
        let mut branches = Self {
            bands: [None; BANDS],
            dynamics,
            held: [None; BANDS],
            moving: 0,
            heard: 0,
            next: 0,
            incoming: DynamicEqualizer::new(rate_hz),
        };
        for (index, band) in bands.into_iter().enumerate() {
            branches.store(index, band, dynamics[index]);
        }
        branches.heard = branches.moving;
        branches.next = branches.moving;
        for index in 0..BANDS {
            let (band, dynamics) = branches.settings(branches.heard, index);
            equalizer.set_band(index, band, dynamics);
        }
        branches
    }

    pub(super) fn moving(&self) -> u32 {
        self.moving
    }

    /// The bands the FIR itself has to filter.
    pub(super) fn static_bands(&self) -> [Option<Band>; BANDS] {
        std::array::from_fn(|index| self.static_band(index))
    }

    /// Takes a band's new settings. True if the FIR has to be redesigned.
    pub(super) fn set_band(
        &mut self,
        index: usize,
        band: Option<Band>,
        dynamics: Dynamics,
        equalizer: &mut DynamicEqualizer,
    ) -> bool {
        if self.bands[index] == band && self.dynamics[index] == dynamics {
            return false;
        }
        let before = (self.static_band(index), self.moving);
        self.store(index, band, dynamics);
        let (band, dynamics) = self.settings(self.heard, index);
        equalizer.set_band(index, band, dynamics);
        if self.is_split() {
            let (band, dynamics) = self.settings(self.next, index);
            self.incoming.set_band(index, band, dynamics);
        }
        before != (self.static_band(index), self.moving)
    }

    /// Whether the FIR that follows needs its own dynamic equalizer.
    pub(super) fn is_split(&self) -> bool {
        self.next != self.heard
    }

    pub(super) fn incoming(&mut self) -> &mut DynamicEqualizer {
        &mut self.incoming
    }

    /// Sets the bands the FIR that follows leaves out.
    pub(super) fn retarget(&mut self, next: u32, equalizer: &DynamicEqualizer) {
        if next == self.next {
            return;
        }
        if !self.is_split() {
            self.incoming.copy_from(equalizer);
        }
        self.next = next;
        if self.is_split() {
            for index in 0..BANDS {
                let (band, dynamics) = self.settings(next, index);
                self.incoming.set_band(index, band, dynamics);
            }
        }
    }

    /// The FIR that follows is now the only one heard.
    pub(super) fn commit(&mut self, equalizer: &mut DynamicEqualizer) {
        if self.is_split() {
            std::mem::swap(equalizer, &mut self.incoming);
            self.heard = self.next;
        }
    }

    pub(super) fn reset(&mut self) {
        self.incoming.reset();
    }

    fn store(&mut self, index: usize, band: Option<Band>, dynamics: Dynamics) {
        self.bands[index] = band;
        self.dynamics[index] = dynamics;
        if band.is_some_and(|band| dynamics.is_active(band.shape)) {
            self.held[index] = band;
            self.moving |= 1 << index;
        } else {
            self.moving &= !(1 << index);
        }
    }

    fn static_band(&self, index: usize) -> Option<Band> {
        self.bands[index].filter(|_| self.moving & (1 << index) == 0)
    }

    /// One band of the dynamic equalizer behind a FIR that leaves out `mask`.
    fn settings(&self, mask: u32, index: usize) -> (Option<Band>, Dynamics) {
        let dynamics = self.dynamics[index];
        if mask & (1 << index) == 0 {
            (None, Dynamics::default())
        } else if self.moving & (1 << index) != 0 {
            (self.bands[index], dynamics)
        } else {
            let still = Dynamics {
                range_db: 0.0,
                ..dynamics
            };
            (self.bands[index].or(self.held[index]), still)
        }
    }
}
