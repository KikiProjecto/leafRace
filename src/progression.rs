use std::collections::{HashMap, HashSet};

use bevy::prelude::*;

use crate::audio::AudioCue;
use crate::mechanics::RacerStatus;
use crate::race::{PlayerRacer, RacePhase, RaceState, Racer};
use crate::screens::{FrontEnd, Page};
use crate::track::Track;

pub const LEAF_COSTS: [u32; 4] = [0, 450, 700, 950];
pub const RIDER_COSTS: [u32; 4] = [0, 450, 700, 950];
pub const CHECKPOINT_COINS: u32 = 35;
pub const CHECKPOINT_POINTS: u32 = 100;
pub const CHECKPOINTS_PER_LAP: u8 = 3;

#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq)]
pub struct RaceOptions {
    pub laps: u8,
}

impl Default for RaceOptions {
    fn default() -> Self {
        Self { laps: 3 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LapOptionError {
    UnsupportedLapCount,
}

pub fn set_lap_option(options: &mut RaceOptions, laps: u8) -> Result<(), LapOptionError> {
    if matches!(laps, 1 | 3 | 5) {
        options.laps = laps;
        Ok(())
    } else {
        Err(LapOptionError::UnsupportedLapCount)
    }
}

fn local_career_awards_enabled(page: Page, online_room_started: bool) -> bool {
    page == Page::Race && !online_room_started
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreError {
    InvalidLeaf,
    InvalidRider,
    InsufficientCoins { needed: u32 },
}

#[derive(Resource, Debug)]
pub struct CareerProgress {
    pub coins: u32,
    pub points: u32,
    pub unlocked_leaves: [bool; LEAF_COSTS.len()],
    pub equipped_leaf: usize,
    pub unlocked_riders: [bool; RIDER_COSTS.len()],
    pub equipped_rider: usize,
    pub checkpoint: u8,
    pub checkpoint_count: u8,
    pub race_reward_run: Option<u64>,
    active_run: Option<u64>,
    checkpoint_awards: HashMap<(u64, u32), u8>,
    finish_awards: HashSet<u64>,
}

impl Default for CareerProgress {
    fn default() -> Self {
        Self {
            coins: 1_200,
            points: 0,
            unlocked_leaves: [true, false, false, false],
            equipped_leaf: 0,
            unlocked_riders: [true, false, false, false],
            equipped_rider: 0,
            checkpoint: 0,
            checkpoint_count: CHECKPOINTS_PER_LAP,
            race_reward_run: None,
            active_run: None,
            checkpoint_awards: HashMap::new(),
            finish_awards: HashSet::new(),
        }
    }
}

impl CareerProgress {
    fn begin_run(&mut self, run_id: u64) {
        if self.active_run == Some(run_id) {
            return;
        }
        self.checkpoint = 0;
        self.checkpoint_count = CHECKPOINTS_PER_LAP;
        self.race_reward_run = None;
        self.active_run = Some(run_id);
    }
}

pub fn buy_leaf(progress: &mut CareerProgress, leaf: usize) -> Result<(), StoreError> {
    let Some(price) = LEAF_COSTS.get(leaf).copied() else {
        return Err(StoreError::InvalidLeaf);
    };
    if progress.unlocked_leaves[leaf] {
        progress.equipped_leaf = leaf;
        return Ok(());
    }
    if progress.coins < price {
        return Err(StoreError::InsufficientCoins {
            needed: price - progress.coins,
        });
    }
    progress.coins -= price;
    progress.unlocked_leaves[leaf] = true;
    progress.equipped_leaf = leaf;
    Ok(())
}

pub fn buy_rider(progress: &mut CareerProgress, rider: usize) -> Result<(), StoreError> {
    let Some(price) = RIDER_COSTS.get(rider).copied() else {
        return Err(StoreError::InvalidRider);
    };
    if progress.unlocked_riders[rider] {
        progress.equipped_rider = rider;
        return Ok(());
    }
    if progress.coins < price {
        return Err(StoreError::InsufficientCoins {
            needed: price - progress.coins,
        });
    }
    progress.coins -= price;
    progress.unlocked_riders[rider] = true;
    progress.equipped_rider = rider;
    Ok(())
}

pub fn award_checkpoint(
    progress: &mut CareerProgress,
    run_id: u64,
    lap: u32,
    checkpoint: u8,
) -> bool {
    if progress.checkpoint_count == 0
        || progress.checkpoint_count > u8::BITS as u8
        || checkpoint >= progress.checkpoint_count
    {
        return false;
    }
    let entry = progress.checkpoint_awards.entry((run_id, lap)).or_default();
    let mask = 1_u8 << checkpoint;
    if *entry & mask != 0 {
        return false;
    }
    *entry |= mask;
    progress.coins = progress.coins.saturating_add(CHECKPOINT_COINS);
    progress.points = progress.points.saturating_add(CHECKPOINT_POINTS);
    progress.checkpoint = (checkpoint + 1) % progress.checkpoint_count;
    true
}

pub fn award_race_finish(progress: &mut CareerProgress, run_id: u64, place: usize) -> bool {
    if !progress.finish_awards.insert(run_id) {
        return false;
    }
    let (coins, points) = match place {
        1 => (650, 1_000),
        2 => (450, 700),
        3 => (300, 450),
        _ => (200, 250),
    };
    progress.coins = progress.coins.saturating_add(coins);
    progress.points = progress.points.saturating_add(points);
    progress.race_reward_run = Some(run_id);
    true
}

#[derive(Clone, Copy, Debug, Default)]
struct Cursor {
    run_id: u64,
    next_checkpoint: u8,
    observed_lap: u32,
}

pub struct ProgressionPlugin;

impl Plugin for ProgressionPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<RaceOptions>()
            .init_resource::<CareerProgress>()
            .add_systems(
                Update,
                checkpoint_and_finish_awards.after(RacePhase::Resolve),
            );
    }
}

#[allow(clippy::too_many_arguments)]
fn checkpoint_and_finish_awards(
    mut audio: MessageWriter<AudioCue>,
    frontend: Res<FrontEnd>,
    track: Res<Track>,
    options: Res<RaceOptions>,
    race: Res<RaceState>,
    online: Option<Res<crate::online_race::OnlineRaceState>>,
    racers: Query<(Entity, &Racer, &RacerStatus)>,
    player: Query<(Entity, &Racer), With<PlayerRacer>>,
    mut progress: ResMut<CareerProgress>,
    mut cursors: Local<HashMap<&'static str, Cursor>>,
) {
    let online_room_started = online.as_ref().is_some_and(|state| state.room_started);
    if !local_career_awards_enabled(frontend.page, online_room_started) {
        if frontend.page == Page::Lobby {
            cursors.clear();
        }
        return;
    }

    progress.begin_run(race.run_id);
    let Ok((player_entity, player_racer)) = player.single() else {
        return;
    };
    let Ok((_, racer, status)) = racers.get(player_entity) else {
        return;
    };
    let cursor = cursors.entry(player_racer.name).or_default();
    if cursor.run_id != race.run_id {
        *cursor = Cursor {
            run_id: race.run_id,
            next_checkpoint: 0,
            observed_lap: racer.lap,
        };
    }
    let first_unresolved_lap = cursor.observed_lap;
    let mut expected_checkpoint = cursor.next_checkpoint;
    for lap in first_unresolved_lap..=racer.lap {
        if lap > first_unresolved_lap {
            expected_checkpoint = 0;
        }
        for checkpoint in crossed_checkpoints(
            status.previous_distance,
            racer.distance,
            track.length,
            expected_checkpoint,
            lap,
        ) {
            if award_checkpoint(&mut progress, race.run_id, lap, checkpoint) {
                audio.write(AudioCue::Checkpoint);
            }
            expected_checkpoint = (checkpoint + 1) % CHECKPOINTS_PER_LAP;
        }
    }
    cursor.observed_lap = racer.lap;
    cursor.next_checkpoint = expected_checkpoint;
    if racer.lap > first_unresolved_lap {
        audio.write(AudioCue::LapPassed);
    }
    progress.checkpoint = cursor.next_checkpoint;
    progress.checkpoint_count = CHECKPOINTS_PER_LAP;

    if player_racer.lap >= options.laps as u32
        && award_race_finish(&mut progress, race.run_id, race.place)
    {
        audio.write(AudioCue::RaceFinished);
    }
}

fn crossed_checkpoints(
    previous: f32,
    current: f32,
    track_length: f32,
    first_checkpoint: u8,
    lap: u32,
) -> Vec<u8> {
    (first_checkpoint..CHECKPOINTS_PER_LAP)
        .take_while(|checkpoint| {
            let fraction = (*checkpoint + 1) as f32 / (CHECKPOINTS_PER_LAP as f32 + 1.0);
            crossed_absolute_distance(
                previous,
                current,
                (lap as f32 + fraction) * track_length,
                2.0,
            )
        })
        .collect()
}

fn crossed_absolute_distance(previous: f32, current: f32, checkpoint: f32, radius: f32) -> bool {
    current >= previous && checkpoint >= previous - radius && checkpoint <= current + radius
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_cost_coins_once_and_owned_leaf_equips_for_free() {
        let mut career = CareerProgress::default();
        assert_eq!(buy_leaf(&mut career, 1), Ok(()));
        assert_eq!(career.coins, 750);
        assert!(career.unlocked_leaves[1]);
        assert_eq!(career.equipped_leaf, 1);
        assert_eq!(buy_leaf(&mut career, 1), Ok(()));
        assert_eq!(career.coins, 750);
    }

    #[test]
    fn invalid_or_unaffordable_leaf_does_not_mutate_progress() {
        let mut career = CareerProgress {
            coins: 100,
            ..default()
        };
        assert_eq!(buy_leaf(&mut career, 4), Err(StoreError::InvalidLeaf));
        assert_eq!(
            buy_leaf(&mut career, 2),
            Err(StoreError::InsufficientCoins { needed: 600 })
        );
        assert_eq!(career.coins, 100);
        assert_eq!(career.equipped_leaf, 0);
    }

    #[test]
    fn rider_purchase_uses_store_prices_and_owned_riders_equip_for_free() {
        let mut career = CareerProgress {
            coins: 450,
            ..default()
        };
        assert_eq!(buy_rider(&mut career, 1), Ok(()));
        assert_eq!(career.coins, 0);
        assert!(career.unlocked_riders[1]);
        assert_eq!(career.equipped_rider, 1);
        assert_eq!(buy_rider(&mut career, 1), Ok(()));
        assert_eq!(career.coins, 0);
        assert_eq!(buy_rider(&mut career, 4), Err(StoreError::InvalidRider));
        assert_eq!(
            buy_rider(&mut career, 2),
            Err(StoreError::InsufficientCoins { needed: 700 })
        );
        assert_eq!(career.equipped_rider, 1);
    }

    #[test]
    fn only_one_three_and_five_lap_races_are_allowed() {
        let mut options = RaceOptions::default();
        for laps in [1, 3, 5] {
            assert_eq!(set_lap_option(&mut options, laps), Ok(()));
            assert_eq!(options.laps, laps);
        }
        assert_eq!(
            set_lap_option(&mut options, 2),
            Err(LapOptionError::UnsupportedLapCount)
        );
        assert_eq!(options.laps, 5);
    }

    #[test]
    fn online_races_cannot_change_offline_career_rewards() {
        assert!(local_career_awards_enabled(Page::Race, false));
        assert!(!local_career_awards_enabled(Page::Race, true));
        assert!(!local_career_awards_enabled(Page::Online, false));
    }

    #[test]
    fn checkpoint_and_finish_rewards_are_idempotent_per_run_and_lap() {
        let mut career = CareerProgress::default();
        assert!(award_checkpoint(&mut career, 7, 0, 0));
        assert!(!award_checkpoint(&mut career, 7, 0, 0));
        assert!(award_checkpoint(&mut career, 7, 0, 1));
        assert!(award_checkpoint(&mut career, 7, 1, 0));
        assert!(award_checkpoint(&mut career, 8, 0, 0));
        assert_eq!(career.coins, 1_200 + CHECKPOINT_COINS * 4);
        assert!(award_race_finish(&mut career, 7, 1));
        assert!(!award_race_finish(&mut career, 7, 1));
        assert!(award_race_finish(&mut career, 8, 2));
        assert!(!award_race_finish(&mut career, 7, 1));
        assert!(!award_checkpoint(&mut career, 7, 0, CHECKPOINTS_PER_LAP));
    }

    #[test]
    fn checkpoint_sweep_accepts_lap_seam_but_rejects_unrelated_crossing() {
        assert!(crossed_absolute_distance(995.0, 1_007.0, 1_002.0, 2.0));
        assert!(!crossed_absolute_distance(20.0, 30.0, 1_002.0, 2.0));
    }

    #[test]
    fn checkpoints_are_ordered_and_large_sweeps_catch_up() {
        assert_eq!(crossed_checkpoints(200.0, 300.0, 1_000.0, 0, 0), vec![0]);
        assert_eq!(
            crossed_checkpoints(200.0, 900.0, 1_000.0, 0, 0),
            vec![0, 1, 2]
        );
        assert_eq!(crossed_checkpoints(700.0, 760.0, 1_000.0, 2, 0), vec![2]);
        assert_eq!(
            crossed_checkpoints(760.0, 820.0, 1_000.0, 0, 0),
            Vec::<u8>::new()
        );
        assert_eq!(
            crossed_checkpoints(995.0, 1_007.0, 1_000.0, 0, 1),
            Vec::<u8>::new()
        );
    }

    #[test]
    fn checkpoint_sweep_preserves_order_across_lap_seam() {
        assert_eq!(crossed_checkpoints(748.0, 1_255.0, 1_000.0, 2, 0), vec![2]);
        assert_eq!(crossed_checkpoints(748.0, 1_255.0, 1_000.0, 0, 1), vec![0]);
    }

    #[test]
    fn repeated_update_awards_stay_once_and_restart_uses_a_new_run_id() {
        let mut career = CareerProgress::default();
        career.begin_run(12);
        for _ in 0..4 {
            let _ = award_checkpoint(&mut career, 12, 0, 0);
            let _ = award_race_finish(&mut career, 12, 1);
        }
        assert_eq!(career.coins, 1_200 + CHECKPOINT_COINS + 650);
        assert_eq!(career.points, CHECKPOINT_POINTS + 1_000);

        career.begin_run(13);
        for _ in 0..4 {
            let _ = award_checkpoint(&mut career, 13, 0, 0);
            let _ = award_race_finish(&mut career, 13, 2);
        }
        assert_eq!(career.coins, 1_200 + CHECKPOINT_COINS * 2 + 650 + 450);
        assert_eq!(career.points, CHECKPOINT_POINTS * 2 + 1_000 + 700);

        assert!(!award_checkpoint(&mut career, 12, 0, 0));
        assert!(!award_race_finish(&mut career, 12, 1));
    }
}
