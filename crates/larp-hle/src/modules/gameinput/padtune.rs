//! Clean-room controller tuning transforms applied to physical gamepad state
//! after F10 menu input and before keyboard-and-mouse overlay, plus upstream
//! rumble intensity scaling.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use larp_keymap::PadTuning;

use super::{LEFT_SHOULDER, LEFT_STICK, PadState, RIGHT_SHOULDER, RIGHT_STICK};

fn pack(t: PadTuning) -> u64 {
    u64::from(t.rumble_intensity)
        | (u64::from(t.left_deadzone) << 8)
        | (u64::from(t.right_deadzone) << 16)
        | (u64::from(t.trigger_deadzone) << 24)
        | (u64::from(t.pad_invert_y) << 32)
        | (u64::from(t.swap_sticks) << 33)
        | (u64::from(t.swap_bumpers_triggers) << 34)
}

fn unpack(bits: u64) -> PadTuning {
    PadTuning {
        rumble_intensity: (bits & 0xFF) as u8,
        left_deadzone: ((bits >> 8) & 0xFF) as u8,
        right_deadzone: ((bits >> 16) & 0xFF) as u8,
        trigger_deadzone: ((bits >> 24) & 0xFF) as u8,
        pad_invert_y: (bits >> 32) & 1 != 0,
        swap_sticks: (bits >> 33) & 1 != 0,
        swap_bumpers_triggers: (bits >> 34) & 1 != 0,
    }
}

/// Lock-free hot-path cache of [`PadTuning`] keyed by `mnk::keymap_revision()`.
/// All 7 fields fit in 35 bits of a single `AtomicU64`, so steady-state reads
/// in `Hub::poll` and `set_rumble` perform zero allocations and take no locks.
pub(super) struct Cache {
    revision: AtomicU64,
    packed: AtomicU64,
    refresh: Mutex<()>,
}

impl Cache {
    pub(super) fn new() -> Self {
        Self {
            revision: AtomicU64::new(0),
            packed: AtomicU64::new(pack(PadTuning::default())),
            refresh: Mutex::new(()),
        }
    }

    pub(super) fn get(&self, rev: u64, fetch: impl FnOnce() -> Option<PadTuning>) -> PadTuning {
        if rev <= self.revision.load(Ordering::Acquire) {
            return unpack(self.packed.load(Ordering::Relaxed));
        }
        let _guard = self.refresh.lock().unwrap_or_else(PoisonError::into_inner);
        if rev <= self.revision.load(Ordering::Acquire) {
            return unpack(self.packed.load(Ordering::Relaxed));
        }
        let tuning = fetch().unwrap_or_default();
        self.packed.store(pack(tuning), Ordering::Relaxed);
        self.revision.store(rev, Ordering::Release);
        tuning
    }
}

fn stick_deadzone(x: f32, y: f32, pct: u8) -> (f32, f32) {
    let dz = f32::from(pct) / 100.0;
    if dz == 0.0 {
        return (x, y);
    }
    if dz >= 1.0 {
        return (0.0, 0.0);
    }
    let r = (x * x + y * y).sqrt();
    if r <= dz {
        (0.0, 0.0)
    } else {
        let k = ((r - dz) / (1.0 - dz)) / r;
        ((x * k).clamp(-1.0, 1.0), (y * k).clamp(-1.0, 1.0))
    }
}

fn trigger_deadzone(t: f32, pct: u8) -> f32 {
    let dz = f32::from(pct) / 100.0;
    if dz == 0.0 {
        return t;
    }
    if dz >= 1.0 || t <= dz {
        0.0
    } else {
        ((t - dz) / (1.0 - dz)).clamp(0.0, 1.0)
    }
}

/// Applies deadzones, stick/bumper swaps, and camera Y inversion to a physical
/// gamepad reading. Returns `pad` bit-for-bit untouched when `tuning` is default.
pub(super) fn apply(mut pad: PadState, tuning: &PadTuning) -> PadState {
    if *tuning == PadTuning::default() {
        return pad;
    }

    (pad.left_x, pad.left_y) = stick_deadzone(pad.left_x, pad.left_y, tuning.left_deadzone);
    (pad.right_x, pad.right_y) = stick_deadzone(pad.right_x, pad.right_y, tuning.right_deadzone);
    pad.left_trigger = trigger_deadzone(pad.left_trigger, tuning.trigger_deadzone);
    pad.right_trigger = trigger_deadzone(pad.right_trigger, tuning.trigger_deadzone);

    if tuning.swap_sticks {
        std::mem::swap(&mut pad.left_x, &mut pad.right_x);
        std::mem::swap(&mut pad.left_y, &mut pad.right_y);
        let ls = pad.buttons & LEFT_STICK != 0;
        let rs = pad.buttons & RIGHT_STICK != 0;
        pad.buttons &= !(LEFT_STICK | RIGHT_STICK);
        if rs {
            pad.buttons |= LEFT_STICK;
        }
        if ls {
            pad.buttons |= RIGHT_STICK;
        }
    }

    if tuning.swap_bumpers_triggers {
        let lb = pad.buttons & LEFT_SHOULDER != 0;
        let rb = pad.buttons & RIGHT_SHOULDER != 0;
        let lt_pressed = pad.left_trigger >= 0.5;
        let rt_pressed = pad.right_trigger >= 0.5;
        pad.buttons &= !(LEFT_SHOULDER | RIGHT_SHOULDER);
        if lt_pressed {
            pad.buttons |= LEFT_SHOULDER;
        }
        if rt_pressed {
            pad.buttons |= RIGHT_SHOULDER;
        }
        pad.left_trigger = if lb { 1.0 } else { 0.0 };
        pad.right_trigger = if rb { 1.0 } else { 0.0 };
    }

    if tuning.pad_invert_y && pad.right_y != 0.0 {
        pad.right_y = -pad.right_y;
    }

    pad
}

/// Scales a 16-bit rumble motor speed by `pct` (`0..=100`) with half-up rounding.
pub(super) fn scale_rumble(v: u16, pct: u8) -> u16 {
    if pct >= 100 {
        v
    } else {
        ((u32::from(v) * u32::from(pct) + 50) / 100) as u16
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::gameinput::{A, B, MENU, X, Y};

    fn assert_pad_bits_eq(a: PadState, b: PadState) {
        assert_eq!(a.buttons, b.buttons);
        assert_eq!(a.left_trigger.to_bits(), b.left_trigger.to_bits());
        assert_eq!(a.right_trigger.to_bits(), b.right_trigger.to_bits());
        assert_eq!(a.left_x.to_bits(), b.left_x.to_bits());
        assert_eq!(a.left_y.to_bits(), b.left_y.to_bits());
        assert_eq!(a.right_x.to_bits(), b.right_x.to_bits());
        assert_eq!(a.right_y.to_bits(), b.right_y.to_bits());
    }

    #[test]
    fn default_tuning_is_bit_for_bit_identity() {
        let pad = PadState {
            buttons: A | LEFT_SHOULDER | RIGHT_STICK | MENU,
            left_trigger: 0.123_456_79,
            right_trigger: -0.0,
            left_x: -0.0,
            left_y: 1.0e-40_f32, // subnormal
            right_x: 0.333_333_34,
            right_y: -0.999_969_5,
        };
        let out = apply(pad, &PadTuning::default());
        assert_pad_bits_eq(out, pad);
    }

    #[test]
    fn stick_radial_deadzone_edge_unit_monotonicity_and_direction() {
        let tuning = PadTuning {
            left_deadzone: 20,
            ..PadTuning::default()
        };

        // Inside and exactly on deadzone edge -> (0.0, 0.0).
        for (x, y) in [(0.0, 0.0), (0.1, 0.0), (0.12, 0.16), (-0.20, 0.0)] {
            let out = apply(
                PadState {
                    left_x: x,
                    left_y: y,
                    right_x: 0.1,
                    right_y: -0.1,
                    ..Default::default()
                },
                &tuning,
            );
            assert_eq!((out.left_x, out.left_y), (0.0, 0.0), "input ({x}, {y})");
            // Right stick deadzone is 0%, so right stick stays untouched.
            assert_eq!(out.right_x.to_bits(), 0.1_f32.to_bits());
            assert_eq!(out.right_y.to_bits(), (-0.1_f32).to_bits());
        }

        // At r == 1.0 across multiple angles -> magnitude 1.0 within 1e-6, direction preserved.
        for deg in [0.0_f32, 30.0, 45.0, 120.0, 215.0, 315.0] {
            let rad = deg.to_radians();
            let (x, y) = (rad.cos(), rad.sin());
            let out = apply(
                PadState {
                    left_x: x,
                    left_y: y,
                    ..Default::default()
                },
                &tuning,
            );
            let mag = (out.left_x * out.left_x + out.left_y * out.left_y).sqrt();
            assert!((mag - 1.0).abs() < 1e-6, "deg={deg}, mag={mag}");
            assert!((out.left_x - x).abs() < 1e-6, "deg={deg}");
            assert!((out.left_y - y).abs() < 1e-6, "deg={deg}");
        }

        // Monotone with r and direction preserved along an arbitrary ray.
        let angle = 0.7_f32;
        let (dx, dy) = (angle.cos(), angle.sin());
        let mut prev_mag = 0.0_f32;
        for step in 21..=100 {
            let r = step as f32 / 100.0;
            let out = apply(
                PadState {
                    left_x: dx * r,
                    left_y: dy * r,
                    ..Default::default()
                },
                &tuning,
            );
            let mag = (out.left_x * out.left_x + out.left_y * out.left_y).sqrt();
            assert!(mag > prev_mag, "not monotone at r={r}: {mag} <= {prev_mag}");
            let ux = out.left_x / mag;
            let uy = out.left_y / mag;
            assert!((ux - dx).abs() < 1e-6, "x dir mismatch at r={r}");
            assert!((uy - dy).abs() < 1e-6, "y dir mismatch at r={r}");
            prev_mag = mag;
        }
    }

    #[test]
    fn trigger_deadzone_endpoints_and_rescaling() {
        let tuning = PadTuning {
            trigger_deadzone: 25,
            ..PadTuning::default()
        };

        let at_zero = apply(
            PadState {
                left_trigger: 0.0,
                right_trigger: 0.15,
                ..Default::default()
            },
            &tuning,
        );
        assert_eq!(at_zero.left_trigger, 0.0);
        assert_eq!(at_zero.right_trigger, 0.0);

        let at_edge = apply(
            PadState {
                left_trigger: 0.25,
                right_trigger: 1.0,
                ..Default::default()
            },
            &tuning,
        );
        assert_eq!(at_edge.left_trigger, 0.0);
        assert!((at_edge.right_trigger - 1.0).abs() < 1e-6);

        let mid = apply(
            PadState {
                left_trigger: 0.625, // halfway between 0.25 and 1.0
                ..Default::default()
            },
            &tuning,
        );
        assert!((mid.left_trigger - 0.5).abs() < 1e-6);
    }

    #[test]
    fn swap_sticks_swaps_axes_and_stick_click_bits() {
        let tuning = PadTuning {
            swap_sticks: true,
            ..PadTuning::default()
        };

        let left_only = apply(
            PadState {
                buttons: A | LEFT_STICK,
                left_x: 0.25,
                left_y: -0.5,
                right_x: -0.75,
                right_y: 0.9,
                ..Default::default()
            },
            &tuning,
        );
        assert_eq!(left_only.left_x, -0.75);
        assert_eq!(left_only.left_y, 0.9);
        assert_eq!(left_only.right_x, 0.25);
        assert_eq!(left_only.right_y, -0.5);
        assert_eq!(left_only.buttons, A | RIGHT_STICK);

        let right_only = apply(
            PadState {
                buttons: B | RIGHT_STICK,
                ..Default::default()
            },
            &tuning,
        );
        assert_eq!(right_only.buttons, B | LEFT_STICK);

        let both = apply(
            PadState {
                buttons: X | LEFT_STICK | RIGHT_STICK,
                ..Default::default()
            },
            &tuning,
        );
        assert_eq!(both.buttons, X | LEFT_STICK | RIGHT_STICK);
    }

    #[test]
    fn swap_bumpers_triggers_swaps_both_ways() {
        let tuning = PadTuning {
            swap_bumpers_triggers: true,
            ..PadTuning::default()
        };

        // Bumpers -> triggers (1.0), triggers (0.0) -> bumpers off.
        let bumpers_held = apply(
            PadState {
                buttons: A | LEFT_SHOULDER | RIGHT_SHOULDER,
                left_trigger: 0.0,
                right_trigger: 0.49,
                ..Default::default()
            },
            &tuning,
        );
        assert_eq!(bumpers_held.buttons, A);
        assert_eq!(bumpers_held.left_trigger, 1.0);
        assert_eq!(bumpers_held.right_trigger, 1.0);

        // Triggers >= 0.5 -> bumper bits, bumpers off -> triggers 0.0.
        let triggers_held = apply(
            PadState {
                buttons: Y,
                left_trigger: 0.5,
                right_trigger: 0.85,
                ..Default::default()
            },
            &tuning,
        );
        assert_eq!(triggers_held.buttons, Y | LEFT_SHOULDER | RIGHT_SHOULDER);
        assert_eq!(triggers_held.left_trigger, 0.0);
        assert_eq!(triggers_held.right_trigger, 0.0);

        // Cross case: LB + RT held simultaneously -> LT=1.0, RB set.
        let mixed = apply(
            PadState {
                buttons: LEFT_SHOULDER,
                left_trigger: 0.2,
                right_trigger: 0.75,
                ..Default::default()
            },
            &tuning,
        );
        assert_eq!(mixed.buttons, RIGHT_SHOULDER);
        assert_eq!(mixed.left_trigger, 1.0);
        assert_eq!(mixed.right_trigger, 0.0);
    }

    #[test]
    fn pad_invert_y_negates_camera_stick_after_swap_sticks() {
        let raw = PadState {
            left_x: 0.2,
            left_y: 0.8,
            right_x: -0.3,
            right_y: 0.6,
            ..Default::default()
        };

        // Without SwapSticks: right_y is negated, left_y is untouched.
        let invert_only = apply(
            raw,
            &PadTuning {
                pad_invert_y: true,
                ..PadTuning::default()
            },
        );
        assert_eq!(invert_only.left_y, 0.8);
        assert_eq!(invert_only.right_y, -0.6);

        // With SwapSticks + PadInvertY: swap moves raw left_y (0.8) into right_y,
        // then PadInvertY negates right_y to -0.8; raw right_y (0.6) moves into left_y untouched.
        let swap_and_invert = apply(
            raw,
            &PadTuning {
                swap_sticks: true,
                pad_invert_y: true,
                ..PadTuning::default()
            },
        );
        assert_eq!(swap_and_invert.left_x, -0.3);
        assert_eq!(swap_and_invert.left_y, 0.6);
        assert_eq!(swap_and_invert.right_x, 0.2);
        assert_eq!(swap_and_invert.right_y, -0.8);
    }

    #[test]
    fn scale_rumble_identity_zero_and_half_rounding() {
        for v in 0..=u16::MAX {
            assert_eq!(scale_rumble(v, 100), v, "100% must be identity for {v}");
            assert_eq!(scale_rumble(v, 0), 0, "0% must be zero for {v}");
        }
        assert_eq!(scale_rumble(0, 50), 0);
        assert_eq!(scale_rumble(1, 50), 1);
        assert_eq!(scale_rumble(2, 50), 1);
        assert_eq!(scale_rumble(3, 50), 2);
        assert_eq!(scale_rumble(100, 50), 50);
        assert_eq!(scale_rumble(u16::MAX, 50), 32768);
        assert_eq!(scale_rumble(u16::MAX, 100), u16::MAX);
    }
}
