use bevy::prelude::*;

use crate::race::{MAX_LATERAL, Racer};

pub const MAX_ENERGY: f32 = 100.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WeaponKind {
    #[default]
    AcornBolt,
    ThornMine,
    PollenPulse,
}

impl WeaponKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::AcornBolt => "Acorn bolt",
            Self::ThornMine => "Thorn mine",
            Self::PollenPulse => "Pollen pulse",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::AcornBolt => Self::ThornMine,
            Self::ThornMine => Self::PollenPulse,
            Self::PollenPulse => Self::AcornBolt,
        }
    }
}

#[derive(Component, Debug)]
pub struct RacerStatus {
    pub energy: f32,
    pub boost_remaining: f32,
    pub boost_cooldown: f32,
    pub shield_remaining: f32,
    pub shield_cooldown: f32,
    pub slow_remaining: f32,
    pub hit_recovery: f32,
    pub weapon_cooldown: f32,
    pub selected_weapon: WeaponKind,
    pub hits_dealt: u32,
    pub hits_taken: u32,
    pub previous_distance: f32,
    pub notice: &'static str,
    pub notice_remaining: f32,
}

impl Default for RacerStatus {
    fn default() -> Self {
        Self {
            energy: MAX_ENERGY,
            boost_remaining: 0.0,
            boost_cooldown: 0.0,
            shield_remaining: 0.0,
            shield_cooldown: 0.0,
            slow_remaining: 0.0,
            hit_recovery: 0.0,
            weapon_cooldown: 0.0,
            selected_weapon: WeaponKind::default(),
            hits_dealt: 0,
            hits_taken: 0,
            previous_distance: 0.0,
            notice: "",
            notice_remaining: 0.0,
        }
    }
}

impl RacerStatus {
    pub fn tick(&mut self, dt: f32) {
        let dt = dt.max(0.0);
        self.energy = (self.energy + 7.5 * dt).min(MAX_ENERGY);
        self.boost_remaining = (self.boost_remaining - dt).max(0.0);
        self.boost_cooldown = (self.boost_cooldown - dt).max(0.0);
        self.shield_remaining = (self.shield_remaining - dt).max(0.0);
        self.shield_cooldown = (self.shield_cooldown - dt).max(0.0);
        self.slow_remaining = (self.slow_remaining - dt).max(0.0);
        self.hit_recovery = (self.hit_recovery - dt).max(0.0);
        self.weapon_cooldown = (self.weapon_cooldown - dt).max(0.0);
        self.notice_remaining = (self.notice_remaining - dt).max(0.0);
        if self.notice_remaining <= 0.0 {
            self.notice = "";
        }
    }
}

#[derive(Resource, Default, Debug)]
pub struct FlightActions {
    pub steer: f32,
    pub lift: f32,
    pub throttle: f32,
    pub boost_pressed: bool,
    pub shield_pressed: bool,
    pub fire_pressed: bool,
    pub next_weapon_pressed: bool,
    pub selected_weapon: Option<WeaponKind>,
    pub recenter_pressed: bool,
}

pub fn apply_hit(
    racer: &mut Racer,
    status: &mut RacerStatus,
    speed_loss: f32,
    slow_seconds: f32,
    lateral_push: f32,
    notice: &'static str,
) -> bool {
    if status.hit_recovery > 0.0 {
        return false;
    }
    if status.shield_remaining > 0.0 {
        status.notice = "Bark guard blocked the impact";
        status.notice_remaining = 1.1;
        status.hit_recovery = 0.25;
        return false;
    }
    racer.speed = (racer.speed - speed_loss.max(0.0)).max(18.0);
    racer.target_lateral = (racer.target_lateral + lateral_push).clamp(-MAX_LATERAL, MAX_LATERAL);
    status.slow_remaining = status.slow_remaining.max(slow_seconds);
    status.hit_recovery = 1.0;
    status.hits_taken += 1;
    status.notice = notice;
    status.notice_remaining = 1.8;
    true
}

pub fn signed_track_delta(from: f32, to: f32, length: f32) -> f32 {
    (to - from + length * 0.5).rem_euclid(length) - length * 0.5
}

pub fn crossed_distance(
    previous: f32,
    current: f32,
    obstacle: f32,
    length: f32,
    radius: f32,
) -> bool {
    let travel = (current - previous).max(0.0);
    let ahead = signed_track_delta(previous, obstacle, length);
    ahead >= -radius && ahead <= travel + radius
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swept_overlap_covers_wrap_and_fast_motion() {
        assert!(crossed_distance(995.0, 1008.0, 2.0, 1000.0, 2.0));
        assert!(crossed_distance(10.0, 20.0, 16.0, 1000.0, 1.0));
        assert!(!crossed_distance(10.0, 20.0, 40.0, 1000.0, 1.0));
        assert!(!crossed_distance(30.0, 40.0, 16.0, 1000.0, 1.0));
    }
}
