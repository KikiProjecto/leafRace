use bevy::prelude::*;

use crate::mechanics::RacerStatus;
use crate::models;
use crate::progression::RaceOptions;
use crate::screens::{FrontEnd, MenuInput, Page};
use crate::track::{Track, WIDTH};

pub const MAX_LATERAL: f32 = WIDTH * 0.5 - 1.5;
pub const MAX_VERTICAL: f32 = 6.0;
pub const START_SPEED: f32 = 40.0;
pub const RIDER_HOVER_HEIGHT: f32 = 0.65;
pub const MIN_SPEED: f32 = 18.0;
const BOOST_SPEED: f32 = 18.0;

// Every race system uses the same bounded step after a long frame.
pub fn race_dt(time: &Time) -> f32 {
    time.delta_secs().min(0.05)
}

#[derive(Component)]
pub struct Racer {
    pub name: &'static str,
    pub distance: f32,
    pub lateral: f32,
    pub vertical: f32,
    pub speed: f32,
    pub target_lateral: f32,
    pub target_vertical: f32,
    pub max_speed: f32,
    pub phase: f32,
    pub lap: u32,
}

#[derive(Component)]
pub struct PlayerRacer;

#[derive(Component)]
struct StartingSlot(usize);

#[derive(Resource, Default)]
pub struct RaceState {
    pub finished: bool,
    pub place: usize,
    pub lap: u32,
    pub racers: usize,
    pub elapsed: f32,
    pub run_id: u64,
}

impl RaceState {
    pub fn restart(&mut self) {
        self.finished = false;
        self.place = 1;
        self.lap = 0;
        self.elapsed = 0.0;
        self.run_id = self.run_id.wrapping_add(1);
    }
}

pub struct RacePlugin;

#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RaceStep;

#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RacePhase {
    Reset,
    Effects,
    Input,
    Controls,
    Actions,
    Movement,
    Hazards,
    Projectiles,
    Resolve,
}

impl Plugin for RacePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<RaceState>()
            .init_resource::<RaceOptions>()
            .init_resource::<crate::mechanics::FlightActions>()
            .add_systems(Startup, spawn_racers)
            .configure_sets(Update, RaceStep.after(MenuInput))
            .configure_sets(
                Update,
                (
                    RacePhase::Reset,
                    RacePhase::Effects,
                    RacePhase::Input,
                    RacePhase::Controls,
                    RacePhase::Actions,
                    RacePhase::Movement,
                    RacePhase::Hazards,
                    RacePhase::Projectiles,
                    RacePhase::Resolve,
                )
                    .chain()
                    .in_set(RaceStep),
            )
            .add_systems(
                Update,
                (
                    reset_grid.in_set(RacePhase::Reset),
                    tick_race.in_set(RacePhase::Effects).run_if(race_active),
                    crate::player::read_flight_actions.in_set(RacePhase::Input),
                    (crate::player::player_controls, crate::ai::ai_controls)
                        .in_set(RacePhase::Controls)
                        .run_if(race_active),
                    move_racers.in_set(RacePhase::Movement).run_if(race_active),
                    update_race_state
                        .in_set(RacePhase::Resolve)
                        .run_if(race_active),
                ),
            );
    }
}

pub fn race_active(frontend: Res<FrontEnd>, state: Res<RaceState>) -> bool {
    frontend.page == Page::Race && !state.finished
}

const LANES: [f32; 4] = [-7.5, -2.5, 2.5, 7.5];
const SHIRTS: [Color; 4] = [
    Color::srgb(0.85, 0.20, 0.20),
    Color::srgb(0.20, 0.45, 0.90),
    Color::srgb(0.95, 0.75, 0.15),
    Color::srgb(0.65, 0.25, 0.80),
];
const LEAVES: [Color; 4] = [
    Color::srgb(0.36, 0.72, 0.26),
    Color::srgb(0.22, 0.55, 0.30),
    Color::srgb(0.55, 0.70, 0.20),
    Color::srgb(0.28, 0.62, 0.45),
];
const NAMES: [&str; 4] = ["SPROUT", "WILLOW", "PIP", "BUDDY"];

fn spawn_racers(
    mut commands: Commands,
    track: Res<Track>,
    textures: Res<crate::textures::GameTextures>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    for i in 0..LANES.len() {
        let is_player = i == 0;
        let (distance, lateral, transform) = grid_pose(&track, i);
        let entity = commands
            .spawn((
                Racer {
                    name: NAMES[i],
                    distance,
                    lateral,
                    vertical: 0.0,
                    speed: START_SPEED,
                    target_lateral: lateral,
                    target_vertical: 0.0,
                    max_speed: if is_player {
                        76.0
                    } else {
                        72.0 - i as f32 * 1.5
                    },
                    phase: i as f32 * 1.9,
                    lap: 0,
                },
                RacerStatus {
                    previous_distance: distance,
                    ..default()
                },
                StartingSlot(i),
                transform,
                Visibility::default(),
                Name::new(NAMES[i]),
            ))
            .id();

        models::spawn_rider(
            &mut commands,
            entity,
            &mut meshes,
            &mut materials,
            models::RiderAppearance {
                shirt: SHIRTS[i],
                leaf_color: LEAVES[i],
                player_rider: is_player,
            },
            &textures,
        );

        if is_player {
            commands.entity(entity).insert(PlayerRacer);
        }
    }
    commands.insert_resource(RaceState {
        racers: LANES.len(),
        place: 1,
        ..default()
    });
}

fn grid_pose(track: &Track, slot: usize) -> (f32, f32, Transform) {
    let distance = -(slot as f32) * 3.0;
    let lateral = LANES[slot];
    let sample = track.sample(distance);
    let position = sample.pos + sample.right * lateral + sample.up * RIDER_HOVER_HEIGHT;
    let pose =
        Transform::from_translation(position).looking_at(position + sample.tangent, sample.up);
    (distance, lateral, pose)
}

fn reset_grid(
    state: Res<RaceState>,
    track: Res<Track>,
    mut last_run: Local<u64>,
    mut racers: Query<(&StartingSlot, &mut Racer, &mut Transform, &mut RacerStatus)>,
) {
    if *last_run == state.run_id {
        return;
    }
    *last_run = state.run_id;
    for (slot, mut racer, mut transform, mut status) in &mut racers {
        let (distance, lateral, pose) = grid_pose(&track, slot.0);
        racer.distance = distance;
        racer.lateral = lateral;
        racer.vertical = 0.0;
        racer.speed = START_SPEED;
        racer.target_lateral = lateral;
        racer.target_vertical = 0.0;
        racer.lap = 0;
        *transform = pose;
        *status = RacerStatus {
            previous_distance: distance,
            ..default()
        };
    }
}

fn tick_race(
    time: Res<Time>,
    mut state: ResMut<RaceState>,
    mut racers: Query<(&Racer, &mut RacerStatus)>,
) {
    let dt = race_dt(&time);
    state.elapsed += dt;
    for (racer, mut status) in &mut racers {
        status.previous_distance = racer.distance;
        status.tick(dt);
    }
}

fn move_racers(
    time: Res<Time>,
    track: Res<Track>,
    state: Res<RaceState>,
    mut racers: Query<(&mut Racer, &mut Transform, &RacerStatus)>,
) {
    let dt = race_dt(&time);
    let follow = 1.0 - (-12.0 * dt).exp();
    for (mut racer, mut transform, status) in &mut racers {
        let cap = if status.slow_remaining > 0.0 {
            racer.max_speed * 0.73
        } else if status.boost_remaining > 0.0 {
            let boosted_speed = racer.max_speed + BOOST_SPEED;
            racer.speed = (racer.speed + 55.0 * dt).min(boosted_speed);
            boosted_speed
        } else {
            racer.max_speed
        };
        if status.slow_remaining > 0.0 && status.boost_remaining > 0.0 {
            // An active boost clears pollen slow without extending its duration.
            racer.speed = (racer.speed + 58.0 * dt).min(racer.max_speed + BOOST_SPEED);
        }
        if racer.speed > cap {
            racer.speed = (racer.speed - 72.0 * dt).max(cap);
        }
        racer.distance += racer.speed * dt;
        racer.lateral += (racer.target_lateral - racer.lateral) * follow;
        racer.target_vertical = racer.target_vertical.clamp(0.0, MAX_VERTICAL);
        racer.vertical = (racer.vertical + (racer.target_vertical - racer.vertical) * follow)
            .clamp(0.0, MAX_VERTICAL);
        racer.lap = (racer.distance.max(0.0) / track.length) as u32;

        let s = track.sample(racer.distance);
        let bob = 0.12 * (state.elapsed * 2.4 + racer.phase).sin();
        let pos =
            s.pos + s.right * racer.lateral + s.up * (racer.vertical + RIDER_HOVER_HEIGHT + bob);
        let steer = racer.target_lateral - racer.lateral;
        let lift = racer.target_vertical - racer.vertical;
        let facing = pos + s.tangent + s.right * (steer * 0.055) + s.up * (lift * 0.055);

        let base = Transform::from_translation(pos).looking_at(facing, s.up);
        let bank = Quat::from_axis_angle(s.tangent, (steer * 0.11).clamp(-0.29, 0.29));
        transform.translation = pos;
        transform.rotation = bank * base.rotation;
    }
}

fn update_race_state(
    mut state: ResMut<RaceState>,
    options: Res<RaceOptions>,
    online_client: Option<Res<crate::online::OnlineClient>>,
    online_race: Option<Res<crate::online_race::OnlineRaceState>>,
    rivals: Query<(Entity, &Racer), Without<PlayerRacer>>,
    player: Query<&Racer, With<PlayerRacer>>,
) {
    let Ok(player) = player.single() else { return };
    let local_name = online_client
        .as_ref()
        .and_then(|client| client.view().username.as_deref());
    let online = online_race
        .as_deref()
        .filter(|race| race.room_started && local_name.is_some());
    state.place = if let Some(online) = online {
        let host = online
            .active_room
            .as_ref()
            .is_some_and(|room| Some(room.host.as_str()) == local_name);
        if host {
            1 + rivals
                .iter()
                .filter(|(entity, racer)| {
                    online.controls_entity(*entity) && racer.distance > player.distance
                })
                .count()
        } else {
            1 + online
                .remote_riders
                .iter()
                .filter(|rider| Some(rider.username.as_str()) != local_name)
                .filter(|rider| rider.distance > player.distance)
                .count()
        }
    } else {
        1 + rivals
            .iter()
            .filter(|(_, rival)| rival.distance > player.distance)
            .count()
    };
    state.lap = player.lap;
    state.finished = state.lap >= u32::from(options.laps);
}
