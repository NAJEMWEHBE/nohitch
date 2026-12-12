//! Which device the player touched last: a PlayStation pad, an Xbox pad
//! (every other pad type too), or the keyboard and mouse.
//!
//! [`Tracker::observe`] is pure: each poll hands it the host's pad slots
//! with their family (before the Input Mode gate and the merge), the keys
//! held, and the three mouse paths' activity counters, with the time. It
//! returns the active family. A pad button, a key, a mouse click or a wheel
//! notch switches at once; a stick or trigger only once it is past
//! [`DEAD_ZONE`] for [`HOLD_US`], and the mouse's motion only once it has
//! gone on that long, so stick drift and one stray nudge never flip it.
//! Of two pads, the one whose input crossed the threshold last wins. A pad
//! plugged in switches to it; the active pad unplugged falls back to
//! another pad, else to the keyboard and mouse.
//!
//! The mouse paths count into [`MouseActivity`] cells: native mouse look
//! ([`NATIVE_LOOK`]) and menu mouse ([`MENU_MOUSE`]) from their hooks, the
//! stick-emulated mouse ([`STICK_MOUSE`]) from `mnk`. Each count is one
//! relaxed atomic add.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use larp_gpu::livetelemetry::{InputFamily, InputPad, InputTelemetry, SdlTypes};
use larp_keymap::{InputMode, PromptProfile};

use super::{PADS, PadState};

/// A stick or trigger counts as input past this (of 1).
pub(crate) const DEAD_ZONE: f32 = 0.5;
/// How long a stick, a trigger or the mouse's motion must go on before it
/// switches the family (microseconds).
pub(crate) const HOLD_US: u64 = 100_000;
/// The mouse's motion is one movement while its pauses are shorter than
/// this (a 125 Hz mouse reports every 8 ms; polls can fall between).
pub(crate) const MOTION_GAP_US: u64 = 50_000;

/// A pad's family, from its type (`sdl::family_of`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PadFamily {
    PlayStation,
    /// Xbox pads, and every pad that is not a PlayStation one.
    #[default]
    Xbox,
}

impl PadFamily {
    pub(crate) fn input_family(self) -> InputFamily {
        match self {
            PadFamily::PlayStation => InputFamily::PlayStation,
            PadFamily::Xbox => InputFamily::Xbox,
        }
    }
}

/// One mouse path's activity since the start: motion counts, button
/// presses, wheel notches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MouseCounters {
    pub motion: u64,
    pub clicks: u64,
    pub wheel: u64,
}

/// A mouse path's counters, counted by its hook.
pub(crate) struct MouseActivity {
    motion: AtomicU64,
    clicks: AtomicU64,
    wheel: AtomicU64,
}

impl MouseActivity {
    pub(crate) const fn new() -> Self {
        MouseActivity { motion: AtomicU64::new(0), clicks: AtomicU64::new(0), wheel: AtomicU64::new(0) }
    }

    /// The mouse moved by `counts` (any axis, any sign: their size).
    pub(crate) fn motion(&self, counts: u64) {
        self.motion.fetch_add(counts, Relaxed);
    }

    /// A button went down.
    pub(crate) fn click(&self) {
        self.clicks.fetch_add(1, Relaxed);
    }

    /// The wheel turned by `notches` (their size).
    pub(crate) fn wheel(&self, notches: u64) {
        self.wheel.fetch_add(notches.max(1), Relaxed);
    }

    pub(crate) fn read(&self) -> MouseCounters {
        MouseCounters {
            motion: self.motion.load(Relaxed),
            clicks: self.clicks.load(Relaxed),
            wheel: self.wheel.load(Relaxed),
        }
    }
}

/// Native mouse look's hook counts here (Ticket 02's `mouselook`).
pub(crate) static NATIVE_LOOK: MouseActivity = MouseActivity::new();
/// Menu mouse's hook counts here (Ticket 02's `menumouse`).
pub(crate) static MENU_MOUSE: MouseActivity = MouseActivity::new();
/// The stick-emulated mouse (`mnk`) counts here.
pub(crate) static STICK_MOUSE: MouseActivity = MouseActivity::new();

/// The three mouse paths' counters as one poll reads them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Mice {
    pub native_look: MouseCounters,
    pub menu_mouse: MouseCounters,
    pub stick_mouse: MouseCounters,
}

impl Mice {
    /// The process's counters now.
    pub(crate) fn now() -> Mice {
        Mice { native_look: NATIVE_LOOK.read(), menu_mouse: MENU_MOUSE.read(), stick_mouse: STICK_MOUSE.read() }
    }
}

/// See the module's documentation.
#[derive(Debug, Default)]
pub(crate) struct Tracker {
    active: Option<InputFamily>,
    /// When the active family's input crossed its threshold.
    stamp: u64,
    /// Per slot, the family of the pad there at the last poll.
    connected: [Option<PadFamily>; PADS],
    /// Per slot, since when a button has been held.
    buttons_since: [Option<u64>; PADS],
    /// Per slot, since when a stick or trigger has been past the dead zone.
    analog_since: [Option<u64>; PADS],
    /// The keys held at the last poll.
    keys: Vec<u8>,
    /// The mouse counters at the last poll (`None` before the first).
    mice: Option<Mice>,
    /// The mouse's current movement: when it started, when it last moved.
    motion: Option<(u64, u64)>,
}

/// The sum of the three paths' counters.
fn total(mice: &Mice) -> MouseCounters {
    let [a, b, c] = [mice.native_look, mice.menu_mouse, mice.stick_mouse];
    MouseCounters {
        motion: a.motion.wrapping_add(b.motion).wrapping_add(c.motion),
        clicks: a.clicks.wrapping_add(b.clicks).wrapping_add(c.clicks),
        wheel: a.wheel.wrapping_add(b.wheel).wrapping_add(c.wheel),
    }
}

impl Tracker {
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Tracker::default()
    }

    /// One poll at `now_us`: the host's pad slots with their families, the
    /// virtual keys held, the mouse paths' counters. Returns the family
    /// touched last.
    #[cfg(test)]
    pub(crate) fn observe(
        &mut self,
        now_us: u64,
        pads: &[Option<(PadFamily, PadState)>; PADS],
        keys: &[u8],
        mice: &Mice,
    ) -> InputFamily {
        self.observe_in_mode(now_us, pads, keys, mice, InputMode::Auto)
    }

    /// One poll at `now_us` respecting `mode`:
    /// - `InputMode::Controller`: keyboard and mouse never flip `active_family` to PC.
    /// - `InputMode::Kbm`: physical pad inputs/plugs never flip `active_family` away from PC.
    /// - `InputMode::Auto`: both pads and keyboard/mouse compete by latest threshold crossing.
    pub(crate) fn observe_in_mode(
        &mut self,
        now_us: u64,
        pads: &[Option<(PadFamily, PadState)>; PADS],
        keys: &[u8],
        mice: &Mice,
        mode: InputMode,
    ) -> InputFamily {
        let now = now_us;
        let allow_pads = mode != InputMode::Kbm;
        let allow_kbm = mode != InputMode::Controller;
        // Input that crossed its threshold, and when; of several, the latest.
        let mut best: Option<(u64, InputFamily)> = None;
        let mut offer = |at: u64, family: InputFamily| {
            if best.is_none_or(|(t, _)| at > t) {
                best = Some((at, family));
            }
        };

        for (slot, pad) in pads.iter().enumerate() {
            let Some((family, state)) = pad.filter(|_| allow_pads) else {
                self.connected[slot] = None;
                self.buttons_since[slot] = None;
                self.analog_since[slot] = None;
                continue;
            };
            if self.connected[slot] != Some(family) {
                // Plugged in (or another pad in the slot).
                offer(now, family.input_family());
            }
            self.connected[slot] = Some(family);
            if state.buttons != 0 {
                let since = *self.buttons_since[slot].get_or_insert(now);
                offer(since, family.input_family());
            } else {
                self.buttons_since[slot] = None;
            }
            let analog = [state.left_trigger, state.right_trigger, state.left_x, state.left_y, state.right_x, state.right_y]
                .iter()
                .any(|v| v.abs() > DEAD_ZONE);
            if analog {
                let since = *self.analog_since[slot].get_or_insert(now);
                if now.saturating_sub(since) >= HOLD_US {
                    // Offer 1 µs behind `now` so a fresh discrete press on the same poll wins,
                    // while ongoing stick input cleanly reclaims on subsequent polls.
                    offer(now.saturating_sub(1), family.input_family());
                }
            } else {
                self.analog_since[slot] = None;
            }
        }

        if allow_kbm {
            if keys.iter().any(|k| !self.keys.contains(k)) {
                offer(now, InputFamily::Pc);
            }
            self.keys.clear();
            self.keys.extend_from_slice(keys);
        } else {
            self.keys.clear();
        }

        let counters = total(mice);
        if allow_kbm {
            if let Some(before) = self.mice.map(|m| total(&m)) {
                if counters.clicks != before.clicks || counters.wheel != before.wheel {
                    offer(now, InputFamily::Pc);
                }
                if counters.motion != before.motion {
                    let started = match self.motion {
                        Some((started, last)) if now.saturating_sub(last) <= MOTION_GAP_US => started,
                        _ => now,
                    };
                    self.motion = Some((started, now));
                } else if self.motion.is_some_and(|(_, last)| now.saturating_sub(last) > MOTION_GAP_US) {
                    self.motion = None;
                }
                if let Some((started, last)) = self.motion
                    && now.saturating_sub(started) >= HOLD_US
                {
                    offer(last.saturating_sub(1), InputFamily::Pc);
                }
            }
        } else {
            self.motion = None;
        }
        self.mice = Some(*mice);

        // The active pad gone: another pad if one is there, else the keyboard and mouse.
        if let Some(active) = self.active
            && active != InputFamily::Pc
            && !self.connected.iter().flatten().any(|f| f.input_family() == active)
        {
            self.active = Some(self.connected.iter().flatten().next().map_or(InputFamily::Pc, |f| f.input_family()));
        }

        if let Some((at, family)) = best
            && (self.active.is_none() || at > self.stamp)
        {
            self.active = Some(family);
            self.stamp = at;
        }
        self.active()
    }

    /// The family as last observed (keyboard and mouse before any).
    pub(crate) fn active(&self) -> InputFamily {
        self.active.unwrap_or(InputFamily::Pc)
    }
}

/// What a report's `input` fields depend on, to see a change without
/// building them.
type ReportKey = (InputFamily, InputMode, PromptProfile, [Option<PadFamily>; PADS], SdlTypes);

/// The tracker and what the reports last got from it: builds the
/// telemetry's input fields and publishes them when they change.
#[derive(Debug, Default)]
pub(super) struct Report {
    tracker: Tracker,
    /// The pads the names below are of.
    roster: [Option<PadFamily>; PADS],
    names: [Option<String>; PADS],
    /// The fields last published.
    sent: Option<ReportKey>,
}

impl Report {
    pub(super) fn new() -> Self {
        Report::default()
    }

    fn families(pads: &[Option<(PadFamily, PadState)>; PADS]) -> [Option<PadFamily>; PADS] {
        pads.map(|p| p.map(|(family, _)| family))
    }

    /// The pads differ from those last named: ask the source for names.
    pub(super) fn roster_changed(&self, pads: &[Option<(PadFamily, PadState)>; PADS]) -> bool {
        Report::families(pads) != self.roster
    }

    /// The names of `pads`' pads, by slot.
    pub(super) fn set_names(&mut self, pads: &[Option<(PadFamily, PadState)>; PADS], names: [Option<String>; PADS]) {
        self.roster = Report::families(pads);
        self.names = names;
    }

    /// A poll (see [`Tracker::observe`]): the fields go to `publish` when
    /// they changed; a publish that returns false is tried again next poll.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn update(
        &mut self,
        now_us: u64,
        pads: &[Option<(PadFamily, PadState)>; PADS],
        keys: &[u8],
        mice: &Mice,
        mode: InputMode,
        profile: PromptProfile,
        sdl_types: SdlTypes,
        publish: impl FnOnce(InputTelemetry) -> bool,
    ) -> InputFamily {
        let active = self.tracker.observe_in_mode(now_us, pads, keys, mice, mode);
        let key = (active, mode, profile, Report::families(pads), sdl_types);
        if self.sent != Some(key) {
            let pads = pads
                .iter()
                .enumerate()
                .filter_map(|(slot, pad)| {
                    let (family, _) = (*pad)?;
                    let name = self.names[slot]
                        .clone()
                        .filter(|n| !n.trim().is_empty() && self.roster[slot] == Some(family))
                        .unwrap_or_else(|| "Controller".to_string());
                    Some(InputPad { family: family.input_family(), name })
                })
                .collect();
            let state = InputTelemetry {
                active_family: active,
                mode: mode.as_str(),
                prompt_profile: profile.as_str(),
                pads,
                sdl_types,
            };
            if publish(state) {
                self.sent = Some(key);
            }
        }
        active
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: u32 = super::super::A;
    const MS: u64 = 1000;

    fn none() -> [Option<(PadFamily, PadState)>; PADS] {
        [None; PADS]
    }

    fn idle(family: PadFamily) -> Option<(PadFamily, PadState)> {
        Some((family, PadState::default()))
    }

    fn pressed(family: PadFamily) -> Option<(PadFamily, PadState)> {
        Some((family, PadState { buttons: A, ..Default::default() }))
    }

    fn stick(family: PadFamily, x: f32) -> Option<(PadFamily, PadState)> {
        Some((family, PadState { left_x: x, ..Default::default() }))
    }

    /// Drives a tracker over polls every 8 ms with a fake clock.
    struct Run {
        tracker: Tracker,
        now: u64,
        mice: Mice,
    }

    impl Run {
        fn new() -> Run {
            Run { tracker: Tracker::new(), now: 0, mice: Mice::default() }
        }

        fn poll(&mut self, pads: [Option<(PadFamily, PadState)>; PADS], keys: &[u8]) -> InputFamily {
            self.now += 8 * MS;
            self.tracker.observe(self.now, &pads, keys, &self.mice)
        }

        /// `polls` polls of the same input.
        fn hold(&mut self, polls: usize, pads: [Option<(PadFamily, PadState)>; PADS], keys: &[u8]) -> InputFamily {
            let mut last = self.tracker.active();
            for _ in 0..polls {
                last = self.poll(pads, keys);
            }
            last
        }
    }

    #[test]
    fn nothing_connected_is_keyboard_and_mouse() {
        let mut run = Run::new();
        assert_eq!(run.poll(none(), &[]), InputFamily::Pc);
    }

    #[test]
    fn a_pad_there_at_the_start_or_plugged_in_is_the_active_family() {
        let mut run = Run::new();
        let mut pads = none();
        pads[1] = idle(PadFamily::PlayStation);
        assert_eq!(run.poll(pads, &[]), InputFamily::PlayStation);

        let mut run = Run::new();
        assert_eq!(run.poll(none(), &[]), InputFamily::Pc);
        let mut pads = none();
        pads[0] = idle(PadFamily::Xbox);
        assert_eq!(run.poll(pads, &[]), InputFamily::Xbox);
    }

    #[test]
    fn a_key_switches_to_keyboard_and_a_pad_button_switches_back() {
        let mut run = Run::new();
        let mut pads = none();
        pads[0] = idle(PadFamily::PlayStation);
        assert_eq!(run.poll(pads, &[]), InputFamily::PlayStation);
        assert_eq!(run.poll(pads, b"W"), InputFamily::Pc);
        // Holding the key does not keep winning over a later press.
        pads[0] = pressed(PadFamily::PlayStation);
        assert_eq!(run.poll(pads, b"W"), InputFamily::PlayStation);
        // A new key while W is still held is new input.
        pads[0] = idle(PadFamily::PlayStation);
        assert_eq!(run.poll(pads, b"WE"), InputFamily::Pc);
    }

    #[test]
    fn stick_drift_never_flips_the_family() {
        let mut run = Run::new();
        let mut pads = none();
        pads[0] = idle(PadFamily::Xbox);
        run.poll(pads, &[]);
        run.poll(pads, b"W");
        assert_eq!(run.poll(pads, &[]), InputFamily::Pc);
        // A drifting stick under the dead zone, for a long time.
        pads[0] = stick(PadFamily::Xbox, DEAD_ZONE * 0.6);
        assert_eq!(run.hold(200, pads, &[]), InputFamily::Pc);
    }

    #[test]
    fn a_stick_pushed_and_held_switches_after_the_hold_and_a_flick_does_not() {
        let mut run = Run::new();
        let mut pads = none();
        pads[0] = idle(PadFamily::PlayStation);
        run.poll(pads, &[]);
        assert_eq!(run.poll(pads, b"W"), InputFamily::Pc);
        // A flick: past the dead zone for one poll.
        pads[0] = stick(PadFamily::PlayStation, 0.9);
        assert_eq!(run.poll(pads, &[]), InputFamily::Pc);
        pads[0] = idle(PadFamily::PlayStation);
        assert_eq!(run.hold(20, pads, &[]), InputFamily::Pc);
        // Held past the hold time.
        pads[0] = stick(PadFamily::PlayStation, 0.9);
        // The first poll past the dead zone starts the hold: it ends in the
        // poll `polls` after it.
        let polls = HOLD_US.div_ceil(8 * MS) as usize;
        assert_eq!(run.hold(polls - 1, pads, &[]), InputFamily::Pc);
        assert_eq!(run.hold(2, pads, &[]), InputFamily::PlayStation);
    }

    #[test]
    fn with_two_pads_the_one_pressed_last_wins() {
        let mut run = Run::new();
        let mut pads = none();
        pads[0] = idle(PadFamily::PlayStation);
        pads[1] = idle(PadFamily::Xbox);
        run.poll(pads, &[]);
        pads[1] = pressed(PadFamily::Xbox);
        assert_eq!(run.poll(pads, &[]), InputFamily::Xbox);
        // The Xbox pad's button stays held; the DualSense is pressed later.
        pads[0] = pressed(PadFamily::PlayStation);
        assert_eq!(run.poll(pads, &[]), InputFamily::PlayStation);
        assert_eq!(run.hold(10, pads, &[]), InputFamily::PlayStation);
        // The Xbox pad is let go and pressed again: it is last now.
        pads[1] = idle(PadFamily::Xbox);
        run.poll(pads, &[]);
        pads[1] = pressed(PadFamily::Xbox);
        assert_eq!(run.poll(pads, &[]), InputFamily::Xbox);
    }

    #[test]
    fn each_mouse_path_switches_on_clicks_and_wheel_at_once() {
        type Path = fn(&mut Mice) -> &mut MouseCounters;
        let paths: [Path; 3] = [|m| &mut m.native_look, |m| &mut m.menu_mouse, |m| &mut m.stick_mouse];
        for path in paths {
            for (click, notch) in [(1, 0), (0, 1)] {
                let mut run = Run::new();
                let mut pads = none();
                pads[0] = idle(PadFamily::PlayStation);
                assert_eq!(run.poll(pads, &[]), InputFamily::PlayStation);
                let c = path(&mut run.mice);
                c.clicks += click;
                c.wheel += notch;
                assert_eq!(run.poll(pads, &[]), InputFamily::Pc, "click {click}, wheel {notch}");
            }
        }
    }

    #[test]
    fn each_mouse_path_switches_on_motion_that_goes_on_and_a_single_nudge_does_not() {
        type Path = fn(&mut Mice) -> &mut MouseCounters;
        let paths: [Path; 3] = [|m| &mut m.native_look, |m| &mut m.menu_mouse, |m| &mut m.stick_mouse];
        for path in paths {
            let mut run = Run::new();
            let mut pads = none();
            pads[0] = idle(PadFamily::Xbox);
            assert_eq!(run.poll(pads, &[]), InputFamily::Xbox);
            // One stray nudge: motion in a single poll, then none.
            path(&mut run.mice).motion += 3;
            assert_eq!(run.poll(pads, &[]), InputFamily::Xbox);
            assert_eq!(run.hold(30, pads, &[]), InputFamily::Xbox);
            // Real movement: motion every other poll (gaps shorter than the gap limit).
            let mut family = InputFamily::Xbox;
            for k in 0..((HOLD_US / (8 * MS)) as usize + 4) {
                if k % 2 == 0 {
                    path(&mut run.mice).motion += 5;
                }
                family = run.poll(pads, &[]);
            }
            assert_eq!(family, InputFamily::Pc);
        }
    }

    #[test]
    fn the_active_pad_unplugged_falls_back_to_another_pad_then_to_keyboard_and_mouse() {
        let mut run = Run::new();
        let mut pads = none();
        pads[0] = idle(PadFamily::Xbox);
        pads[2] = idle(PadFamily::PlayStation);
        run.poll(pads, &[]);
        pads[2] = pressed(PadFamily::PlayStation);
        assert_eq!(run.poll(pads, &[]), InputFamily::PlayStation);
        // The DualSense goes: the Xbox pad is still there.
        pads[2] = None;
        assert_eq!(run.poll(pads, &[]), InputFamily::Xbox);
        // The Xbox pad goes too.
        pads[0] = None;
        assert_eq!(run.poll(pads, &[]), InputFamily::Pc);
    }

    #[test]
    fn a_pad_family_of_its_type_maps_to_the_report_family() {
        assert_eq!(PadFamily::PlayStation.input_family(), InputFamily::PlayStation);
        assert_eq!(PadFamily::Xbox.input_family(), InputFamily::Xbox);
    }

    #[test]
    fn the_report_publishes_on_change_only_and_retries_a_refused_publish() {
        use larp_keymap::{InputMode, PromptProfile};
        let mut report = Report::new();
        let mut pads = none();
        pads[0] = idle(PadFamily::PlayStation);
        pads[2] = idle(PadFamily::Xbox);
        assert!(report.roster_changed(&pads));
        report.set_names(&pads, [Some("DualSense Wireless Controller".into()), None, None, None]);
        assert!(!report.roster_changed(&pads));

        let mut sent = Vec::new();
        {
            let mut update = |report: &mut Report, now: u64, pads: &[Option<(PadFamily, PadState)>; PADS], keys: &[u8], ok: bool| {
                report.update(now, pads, keys, &Mice::default(), InputMode::Auto, PromptProfile::Auto, SdlTypes::Ok, |s| {
                    if ok {
                        sent.push(s);
                    }
                    ok
                })
            };
            assert_eq!(update(&mut report, 8 * MS, &pads, &[], true), InputFamily::PlayStation);
            // Nothing changed: nothing sent.
            update(&mut report, 16 * MS, &pads, &[], true);
            // A key: keyboard and mouse, but the cell is busy; sent at the next poll.
            update(&mut report, 24 * MS, &pads, b"W", false);
            update(&mut report, 32 * MS, &pads, b"W", true);
        }
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert_eq!(
            sent[0],
            InputTelemetry {
                active_family: InputFamily::PlayStation,
                mode: "auto",
                prompt_profile: "auto",
                pads: vec![
                    InputPad { family: InputFamily::PlayStation, name: "DualSense Wireless Controller".into() },
                    // SDL gave no name: a plain one, never a device path.
                    InputPad { family: InputFamily::Xbox, name: "Controller".into() },
                ],
                sdl_types: SdlTypes::Ok,
            }
        );
        assert_eq!(sent[1].active_family, InputFamily::Pc);

        // A pad unplugged changes the roster.
        pads[2] = None;
        assert!(report.roster_changed(&pads));
    }

    #[test]
    fn mouse_activity_cells_count() {
        let cell = MouseActivity::new();
        cell.motion(4);
        cell.click();
        cell.wheel(0);
        cell.wheel(2);
        assert_eq!(cell.read(), MouseCounters { motion: 4, clicks: 1, wheel: 3 });
    }

    #[test]
    fn continuous_stick_and_mouse_motion_reclaim_active_family_after_interruption() {
        // 1. Stick held before a key tap, crossing HOLD_US after the key tap -> must reclaim PlayStation.
        let mut run = Run::new();
        let mut pads = none();
        pads[0] = idle(PadFamily::PlayStation);
        assert_eq!(run.poll(pads, &[]), InputFamily::PlayStation);
        pads[0] = stick(PadFamily::PlayStation, 0.9);
        assert_eq!(run.hold(4, pads, &[]), InputFamily::PlayStation);
        // Key tapped at ~40ms while stick stays pushed.
        assert_eq!(run.poll(pads, b"W"), InputFamily::Pc);
        // Keep holding stick past HOLD_US (100ms): must reclaim PlayStation.
        assert_eq!(run.hold(16, pads, &[]), InputFamily::PlayStation);

        // 2. Stick already held past HOLD_US, key tapped, stick stays pushed -> reclaims on next poll.
        assert_eq!(run.poll(pads, b"E"), InputFamily::Pc);
        assert_eq!(run.poll(pads, &[]), InputFamily::PlayStation);

        // 3. Continuous mouse motion started before a pad button tap, crossing HOLD_US after -> must reclaim Pc.
        let mut run = Run::new();
        let mut pads = none();
        pads[0] = idle(PadFamily::Xbox);
        assert_eq!(run.poll(pads, &[]), InputFamily::Xbox);
        for _ in 0..4 {
            run.mice.native_look.motion += 5;
            run.poll(pads, &[]);
        }
        // Pad button tapped mid-motion while mouse keeps moving.
        pads[0] = pressed(PadFamily::Xbox);
        run.mice.native_look.motion += 5;
        assert_eq!(run.poll(pads, &[]), InputFamily::Xbox);
        pads[0] = idle(PadFamily::Xbox);
        let mut fam = InputFamily::Xbox;
        for _ in 0..16 {
            run.mice.native_look.motion += 5;
            fam = run.poll(pads, &[]);
        }
        assert_eq!(fam, InputFamily::Pc, "continuous mouse motion must reclaim active_family");

        // 4. Continuous mouse motion already past HOLD_US, interrupted by pad press, keeps moving -> reclaims Pc.
        pads[0] = pressed(PadFamily::Xbox);
        assert_eq!(run.poll(pads, &[]), InputFamily::Xbox);
        pads[0] = idle(PadFamily::Xbox);
        run.mice.native_look.motion += 5;
        assert_eq!(run.poll(pads, &[]), InputFamily::Pc);

        // 5. Mouse STOPS moving, then pad button pressed -> pad stays active even during MOTION_GAP_US coast window.
        pads[0] = pressed(PadFamily::Xbox);
        assert_eq!(run.poll(pads, &[]), InputFamily::Xbox);
        pads[0] = idle(PadFamily::Xbox);
        assert_eq!(run.hold(4, pads, &[]), InputFamily::Xbox);
    }

    #[test]
    fn report_update_respects_input_mode_controller_and_kbm_gates() {
        let mut report = Report::new();
        let mut pads = none();
        pads[0] = idle(PadFamily::PlayStation);
        let mut mice = Mice::default();

        // Start in Controller Only with PlayStation pad connected.
        let active = report.update(
            8 * MS,
            &pads,
            &[],
            &mice,
            InputMode::Controller,
            PromptProfile::Auto,
            SdlTypes::Ok,
            |_| true,
        );
        assert_eq!(active, InputFamily::PlayStation);

        // Keys, mouse clicks, wheel, and motion in Controller Only must NEVER flip active_family to PC.
        mice.stick_mouse.clicks += 3;
        mice.stick_mouse.wheel += 2;
        mice.native_look.motion += 50;
        let active = report.update(
            16 * MS,
            &pads,
            &[b'W', b'E', 0x20],
            &mice,
            InputMode::Controller,
            PromptProfile::Auto,
            SdlTypes::Ok,
            |_| true,
        );
        assert_eq!(active, InputFamily::PlayStation);

        // Returning to Auto with no new input must NOT fire a stale click delta from Controller Only.
        let active = report.update(
            24 * MS,
            &pads,
            &[],
            &mice,
            InputMode::Auto,
            PromptProfile::Auto,
            SdlTypes::Ok,
            |_| true,
        );
        assert_eq!(active, InputFamily::PlayStation);

        // In KB & Mouse Only, physical pad button presses must NEVER flip active_family away from PC.
        pads[0] = pressed(PadFamily::PlayStation);
        let active = report.update(
            32 * MS,
            &pads,
            &[],
            &mice,
            InputMode::Kbm,
            PromptProfile::Auto,
            SdlTypes::Ok,
            |_| true,
        );
        assert_eq!(active, InputFamily::Pc);
    }
}
