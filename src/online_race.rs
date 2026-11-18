//! Host-authoritative, bounded race transport and remote-rider presentation.
//!
//! The room server relays frames. The room host simulates guest inputs and
//! publishes the room snapshot; guests only interpolate host snapshots.

use std::collections::{HashMap, HashSet, VecDeque};

use bevy::prelude::*;

use crate::mechanics::{FlightActions, RacerStatus, WeaponKind, signed_track_delta};
use crate::online::{
    OnlineClient, OnlineEvent, OnlineRequest, OnlineStatus, RemoteRider, RoomInfo,
};
use crate::progression::{RaceOptions, set_lap_option};
use crate::race::{
    MAX_LATERAL, MAX_VERTICAL, MIN_SPEED, PlayerRacer, RIDER_HOVER_HEIGHT, RacePhase, RaceState,
    Racer, START_SPEED,
};
use crate::screens::{FrontEnd, Page};
use crate::track::Track;

const SYNC_INTERVAL: f32 = 0.05;
const INTERPOLATION_DELAY: f32 = 0.10;
const MAX_REMOTE_RACERS: usize = 3;
const MAX_CHAT_LINES: usize = 12;
const REMOTE_SPEED_MAX: f32 = 120.0;
const MAX_ROOM_DISTANCE: f32 = 100_000.0;

#[derive(Resource, Default)]
pub struct OnlineRaceState {
    /// Room copied from the authenticated client view for convenient rendering.
    pub active_room: Option<RoomInfo>,
    /// Public room list for the lobby page.
    pub rooms: Vec<RoomInfo>,
    /// Most recent user-visible server response.
    pub last_notice: Option<String>,
    /// Recent room chat. Old entries are discarded after twelve lines.
    pub chat_log: VecDeque<String>,
    /// Latest validated host snapshot, for the lobby/room status panel.
    pub remote_riders: Vec<RemoteRider>,
    /// True after the room has entered the started state.
    pub room_started: bool,
    /// The current room code after the start transition was applied.
    pub started_room: Option<String>,
    /// Monotonic sequence shared by input and snapshot packets for this connection.
    pub sequence: u64,
    /// Catch-up timer for the 20 Hz network rate.
    accumulator: f32,
    /// Edge-triggered action data retained until the next network tick.
    pending_fire: bool,
    pending_weapon: Option<u8>,
    /// Latest accepted guest inputs, keyed only by joined room member names.
    remote_inputs: HashMap<String, OnlineRemoteInput>,
    /// Freshness filter for host snapshots, keyed by sender.
    last_snapshot_sequence: HashMap<String, u64>,
    binding_room: Option<String>,
    bound_users: Vec<String>,
    remote_slots: HashMap<String, Entity>,
}

impl OnlineRaceState {
    /// Returns true when a room member owns this non-local racer slot.
    pub fn controls_entity(&self, entity: Entity) -> bool {
        self.remote_slots.values().any(|bound| *bound == entity)
    }

    /// Looks up the authenticated room name assigned to a non-local racer slot.
    pub fn username_for_entity(&self, entity: Entity) -> Option<&str> {
        self.remote_slots
            .iter()
            .find(|(_, bound)| **bound == entity)
            .map(|(username, _)| username.as_str())
    }

    /// Returns the newest validated guest controls for a bound offline racer.
    /// The host ignores controls older than 350 ms.
    pub fn input_for_entity(&self, entity: Entity, now_seconds: f32) -> Option<OnlineRemoteInput> {
        let (username, _) = self
            .remote_slots
            .iter()
            .find(|(_, bound)| **bound == entity)?;
        let input = self.remote_inputs.get(username).copied()?;
        (now_seconds - input.received_at <= 0.35).then_some(input)
    }
}

#[derive(Component)]
pub struct RemoteOnlineRacer {
    pub username: String,
    distance: f32,
    lateral: f32,
    vertical: f32,
    speed: f32,
    lap: u32,
    previous: Option<TimedPose>,
    current: TimedPose,
    last_sequence: u64,
    last_seen: f32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct OnlineRemoteInput {
    pub steer: f32,
    pub lift: f32,
    pub throttle: f32,
    pub boost: bool,
    pub guard: bool,
    pub fire: bool,
    pub weapon: u8,
    pub sequence: u64,
    received_at: f32,
}

impl OnlineRemoteInput {
    pub fn selected_weapon(self) -> WeaponKind {
        weapon_from_code(self.weapon)
    }
}

#[derive(Clone, Copy, Debug)]
struct TimedPose {
    at: f32,
    distance: f32,
    lateral: f32,
    vertical: f32,
}

#[derive(Resource)]
struct RemoteVisualAssets {
    leaf: Handle<Mesh>,
    rider: Handle<Mesh>,
    leaves: [Handle<StandardMaterial>; 4],
    outfits: [Handle<StandardMaterial>; 4],
}

pub struct OnlineRacePlugin;

type OnlineRacerVisibilityQuery<'w, 's> =
    Query<'w, 's, (Entity, &'static mut Visibility), (With<Racer>, Without<PlayerRacer>)>;

#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OnlineEventIngest;

impl Plugin for OnlineRacePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<OnlineRaceState>()
            .init_resource::<RaceOptions>()
            .add_systems(Startup, prepare_remote_visuals)
            .add_systems(
                Update,
                drain_online_events
                    .in_set(OnlineEventIngest)
                    .before(crate::screens::MenuInput),
            )
            .add_systems(
                Update,
                capture_action_edges
                    .in_set(RacePhase::Input)
                    .after(crate::player::read_flight_actions),
            )
            .add_systems(
                Update,
                simulate_remote_inputs
                    .in_set(RacePhase::Controls)
                    .after(crate::ai::ai_controls)
                    .run_if(online_race_running),
            )
            .add_systems(
                Update,
                update_online_racer_visibility
                    .in_set(RacePhase::Controls)
                    .after(simulate_remote_inputs),
            )
            .add_systems(
                Update,
                update_remote_visuals
                    .after(RacePhase::Movement)
                    .run_if(online_room_active),
            )
            .add_systems(
                Update,
                send_network_frame
                    .after(RacePhase::Resolve)
                    .run_if(online_race_running),
            );
    }
}

fn prepare_remote_visuals(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let leaf = meshes.add(Sphere::new(1.0).mesh().uv(18, 12));
    let rider = meshes.add(Sphere::new(0.34).mesh().uv(12, 8));
    let leaves = [
        Color::srgb(0.30, 0.86, 0.34),
        Color::srgb(0.20, 0.74, 0.94),
        Color::srgb(0.96, 0.62, 0.20),
        Color::srgb(0.82, 0.38, 0.90),
    ]
    .map(|color| {
        materials.add(StandardMaterial {
            base_color: color,
            perceptual_roughness: 0.72,
            double_sided: true,
            cull_mode: None,
            ..default()
        })
    });
    let outfits = [
        Color::srgb(0.87, 0.25, 0.25),
        Color::srgb(0.22, 0.54, 0.93),
        Color::srgb(0.96, 0.80, 0.19),
        Color::srgb(0.66, 0.32, 0.86),
    ]
    .map(|color| materials.add(color));
    commands.insert_resource(RemoteVisualAssets {
        leaf,
        rider,
        leaves,
        outfits,
    });
}

/// Sole consumer of the transport event queue. It runs before menu systems so
/// `OnlineClient::view` is current when pages render, including when offline.
#[allow(
    clippy::too_many_arguments,
    reason = "Bevy ECS requires explicit independent system parameters for its scheduled resources and queries."
)]
fn drain_online_events(
    mut commands: Commands,
    mut client: Option<ResMut<OnlineClient>>,
    mut state: ResMut<OnlineRaceState>,
    mut frontend: ResMut<FrontEnd>,
    mut race: ResMut<RaceState>,
    mut options: ResMut<RaceOptions>,
    track: Res<Track>,
    assets: Option<Res<RemoteVisualAssets>>,
    mut remote_entities: Query<(Entity, &mut RemoteOnlineRacer)>,
    mut local: Query<
        (
            &mut Racer,
            &mut Transform,
            &mut crate::mechanics::RacerStatus,
        ),
        With<PlayerRacer>,
    >,
    mut rivals: Query<
        (
            &mut Racer,
            &mut Transform,
            &mut crate::mechanics::RacerStatus,
        ),
        Without<PlayerRacer>,
    >,
    time: Res<Time>,
) {
    let Some(client) = client.as_deref_mut() else {
        return;
    };
    state.rooms = client.view().rooms.iter().take(64).cloned().collect();
    let view_room = client.view().room.clone();
    let events = client.drain_events();
    if events.is_empty() {
        if let Some(room) = view_room.as_ref() {
            state.active_room = Some(room.clone());
            state.room_started |= room.started;
            maybe_start_room(
                &mut state,
                &mut frontend,
                &mut race,
                &mut options,
                &track,
                room,
                &mut local,
                &mut rivals,
            );
        }
        return;
    }

    for event in events {
        match event {
            OnlineEvent::Authenticated { username } => {
                state.last_notice = Some(format!("Signed in as {username}."));
            }
            OnlineEvent::LoggedOut => {
                state.last_notice = Some("Signed out.".into());
                clear_room_state(&mut commands, &mut state, &mut remote_entities);
            }
            OnlineEvent::RoomList(rooms) => {
                state.rooms = rooms.into_iter().filter(valid_room).take(64).collect();
                if let Some(room) = state.rooms.first() {
                    state.last_notice = Some(format!(
                        "Found {} public rooms; first code {}.",
                        state.rooms.len(),
                        room.code
                    ));
                } else {
                    state.last_notice = Some("No public rooms are open.".into());
                }
            }
            OnlineEvent::RoomJoined(room) | OnlineEvent::RoomUpdated(room) => {
                if valid_room(&room) {
                    let changed = state
                        .active_room
                        .as_ref()
                        .is_none_or(|active| active.code != room.code);
                    if changed {
                        clear_remote_entities(&mut commands, &mut remote_entities);
                        state.sequence = 0;
                        state.accumulator = 0.0;
                        state.remote_inputs.clear();
                        state.remote_slots.clear();
                        state.binding_room = None;
                        state.bound_users.clear();
                        state.last_snapshot_sequence.clear();
                        state.started_room = None;
                    }
                    state.room_started = room.started;
                    state.active_room = Some(room.clone());
                    state.rooms.clear();
                    state.last_notice = Some(format!(
                        "Room {}: {} of {} racers{}.",
                        room.code,
                        room.players.len(),
                        room.capacity,
                        if room.started {
                            " · race started"
                        } else {
                            " · waiting"
                        }
                    ));
                    maybe_start_room(
                        &mut state,
                        &mut frontend,
                        &mut race,
                        &mut options,
                        &track,
                        &room,
                        &mut local,
                        &mut rivals,
                    );
                    if room.started
                        && let Some(assets) = assets.as_deref()
                    {
                        let local_name = client.view().username.as_deref().unwrap_or_default();
                        for (index, player) in room.players.iter().enumerate() {
                            if player.username == local_name {
                                continue;
                            }
                            let slot = (index % 3) as f32;
                            update_remote_snapshot(
                                &mut commands,
                                &mut remote_entities,
                                assets,
                                &track,
                                RemoteRider {
                                    username: player.username.clone(),
                                    distance: -(index as f32 + 1.0) * 3.0,
                                    lateral: [-2.5, 2.5, 7.5][slot as usize],
                                    vertical: 0.0,
                                    speed: START_SPEED,
                                    lap: 0,
                                },
                                0,
                                time.elapsed_secs(),
                            );
                        }
                    }
                    race.racers = room.players.len();
                }
            }
            OnlineEvent::RoomLeft => {
                state.last_notice = Some("Left the room.".into());
                clear_room_state(&mut commands, &mut state, &mut remote_entities);
                if frontend.page == Page::Race {
                    frontend.page = Page::Lobby;
                    race.finished = true;
                }
            }
            OnlineEvent::Started => {
                state.room_started = true;
                if let Some(mut room) = state.active_room.clone() {
                    room.started = true;
                    state.active_room = Some(room.clone());
                    state.last_notice = Some("The host started the race.".into());
                    maybe_start_room(
                        &mut state,
                        &mut frontend,
                        &mut race,
                        &mut options,
                        &track,
                        &room,
                        &mut local,
                        &mut rivals,
                    );
                }
            }
            OnlineEvent::Chat { from, text } => {
                push_chat(&mut state.chat_log, format!("{from}: {text}"));
                state.last_notice = Some(format!("{from}: {text}"));
            }
            OnlineEvent::RemoteInput {
                from,
                seq,
                steer,
                lift,
                throttle,
                boost,
                guard,
                fire,
                weapon,
            } => {
                let Some(room) = state.active_room.as_ref() else {
                    continue;
                };
                let is_host = client.view().username.as_deref() == Some(room.host.as_str());
                if !is_host
                    || !state.room_started
                    || from == room.host
                    || !room.players.iter().any(|player| player.username == from)
                {
                    continue;
                }
                let current_seq = state
                    .remote_inputs
                    .get(&from)
                    .map_or(0, |input| input.sequence);
                if seq <= current_seq {
                    continue;
                }
                state.remote_inputs.insert(
                    from,
                    OnlineRemoteInput {
                        steer: steer.clamp(-1.0, 1.0),
                        lift: lift.clamp(-1.0, 1.0),
                        throttle: throttle.clamp(-1.0, 1.0),
                        boost,
                        guard,
                        fire,
                        weapon: weapon.min(2),
                        sequence: seq,
                        received_at: time.elapsed_secs(),
                    },
                );
            }
            OnlineEvent::Snapshot { from, seq, riders } => {
                let Some(room) = state.active_room.clone() else {
                    continue;
                };
                if !state.room_started
                    || from != room.host
                    || !room.players.iter().any(|player| player.username == from)
                    || state
                        .last_snapshot_sequence
                        .get(&from)
                        .is_some_and(|last| seq <= *last)
                {
                    continue;
                }
                let Some(assets) = assets.as_deref() else {
                    continue;
                };
                let local_name = client.view().username.as_deref().unwrap_or_default();
                let accepted = riders
                    .iter()
                    .filter(|snapshot| {
                        valid_snapshot(snapshot)
                            && room
                                .players
                                .iter()
                                .any(|player| player.username == snapshot.username)
                    })
                    .take(room.capacity as usize)
                    .cloned()
                    .collect::<Vec<_>>();
                if accepted.len() != riders.len() || accepted.is_empty() {
                    continue;
                }
                state.remote_riders.clone_from(&accepted);
                if local_name == room.host {
                    state.last_snapshot_sequence.insert(from, seq);
                    continue;
                }
                let mut present = HashSet::new();
                for snapshot in accepted {
                    if snapshot.username == local_name
                        || !room
                            .players
                            .iter()
                            .any(|player| player.username == snapshot.username)
                    {
                        continue;
                    }
                    present.insert(snapshot.username.clone());
                    update_remote_snapshot(
                        &mut commands,
                        &mut remote_entities,
                        assets,
                        &track,
                        snapshot,
                        seq,
                        time.elapsed_secs(),
                    );
                }
                for (entity, remote) in &mut remote_entities {
                    if !present.contains(&remote.username) {
                        commands.entity(entity).despawn();
                    }
                }
                state.last_snapshot_sequence.insert(from, seq);
            }
            OnlineEvent::Error { message } => {
                state.last_notice = Some(message.clone());
            }
            OnlineEvent::Disconnected { message } => {
                state.last_notice = Some(message.clone());
                clear_room_state(&mut commands, &mut state, &mut remote_entities);
                if frontend.page == Page::Race {
                    frontend.page = Page::Lobby;
                    race.finished = true;
                }
            }
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "Room startup coordinates Bevy resources, queries, and the room contract in one scheduled transition."
)]
fn maybe_start_room(
    state: &mut OnlineRaceState,
    frontend: &mut FrontEnd,
    race: &mut RaceState,
    options: &mut RaceOptions,
    track: &Track,
    room: &RoomInfo,
    local: &mut Query<
        (
            &mut Racer,
            &mut Transform,
            &mut crate::mechanics::RacerStatus,
        ),
        With<PlayerRacer>,
    >,
    rivals: &mut Query<
        (
            &mut Racer,
            &mut Transform,
            &mut crate::mechanics::RacerStatus,
        ),
        Without<PlayerRacer>,
    >,
) {
    if !room.started || state.started_room.as_deref() == Some(room.code.as_str()) {
        return;
    }
    let _ = set_lap_option(options, room.laps);
    reset_racers(track, local, rivals);
    race.restart();
    race.racers = room.players.len();
    state.started_room = Some(room.code.clone());
    state.room_started = true;
    state.sequence = 0;
    state.accumulator = 0.0;
    state.pending_fire = false;
    state.pending_weapon = None;
    frontend.page = Page::Race;
    frontend.cursor = 0;
}

fn reset_racers(
    track: &Track,
    local: &mut Query<
        (
            &mut Racer,
            &mut Transform,
            &mut crate::mechanics::RacerStatus,
        ),
        With<PlayerRacer>,
    >,
    rivals: &mut Query<
        (
            &mut Racer,
            &mut Transform,
            &mut crate::mechanics::RacerStatus,
        ),
        Without<PlayerRacer>,
    >,
) {
    if let Ok((mut racer, mut transform, mut status)) = local.single_mut() {
        racer.distance = 0.0;
        racer.lateral = -7.5;
        racer.vertical = 0.0;
        racer.speed = START_SPEED;
        racer.target_lateral = -7.5;
        racer.target_vertical = 0.0;
        racer.lap = 0;
        *transform = world_pose(track, 0.0, racer.lateral, 0.0);
        *status = RacerStatus {
            previous_distance: 0.0,
            ..default()
        };
    }
    for (mut racer, mut transform, mut status) in rivals.iter_mut() {
        let slot = match racer.name {
            "WILLOW" => 1,
            "PIP" => 2,
            _ => 3,
        };
        racer.distance = -(slot as f32) * 3.0;
        racer.lateral = [-7.5, -2.5, 2.5, 7.5][slot];
        racer.vertical = 0.0;
        racer.speed = START_SPEED;
        racer.target_lateral = racer.lateral;
        racer.target_vertical = 0.0;
        racer.lap = 0;
        *transform = world_pose(track, racer.distance, racer.lateral, 0.0);
        *status = RacerStatus {
            previous_distance: racer.distance,
            ..default()
        };
    }
}

fn capture_action_edges(
    frontend: Res<FrontEnd>,
    actions: Res<FlightActions>,
    client: Option<Res<OnlineClient>>,
    mut state: ResMut<OnlineRaceState>,
) {
    let Some(client) = client else { return };
    let view = client.view();
    if frontend.page != Page::Race || view.status != OnlineStatus::InRoom || !state.room_started {
        state.pending_fire = false;
        state.pending_weapon = None;
        return;
    }
    state.pending_fire |= actions.fire_pressed;
    if let Some(weapon) = actions.selected_weapon {
        state.pending_weapon = Some(weapon_code(weapon));
    }
}

fn simulate_remote_inputs(
    time: Res<Time>,
    frontend: Res<FrontEnd>,
    client: Option<Res<OnlineClient>>,
    mut state: ResMut<OnlineRaceState>,
    mut racers: Query<(Entity, &mut Racer), Without<PlayerRacer>>,
) {
    if frontend.page != Page::Race || !state.room_started {
        return;
    }
    let Some(client) = client else { return };
    let Some(room) = state.active_room.clone() else {
        return;
    };
    let local_name = client.view().username.clone().unwrap_or_default();
    if local_name != room.host {
        return;
    }
    bind_remote_slots(&mut state, &room, &local_name, &mut racers);
    let dt = time.delta_secs().clamp(0.0, 0.05);
    let now = time.elapsed_secs();
    for (username, entity) in state.remote_slots.clone() {
        let input = state
            .remote_inputs
            .get(&username)
            .copied()
            .filter(|input| now - input.received_at <= 0.35)
            .unwrap_or_default();
        let Ok((_, mut racer)) = racers.get_mut(entity) else {
            continue;
        };
        racer.target_lateral =
            (racer.target_lateral + input.steer * 43.0 * dt).clamp(-MAX_LATERAL, MAX_LATERAL);
        racer.target_vertical =
            (racer.target_vertical + input.lift * 22.0 * dt).clamp(0.0, MAX_VERTICAL);
        let acceleration = if input.throttle > 0.02 {
            29.0 * input.throttle
        } else if input.throttle < -0.02 {
            38.0 * input.throttle
        } else {
            4.0
        };
        racer.speed = (racer.speed + acceleration * dt).clamp(MIN_SPEED, racer.max_speed + 18.0);
    }
}

fn update_online_racer_visibility(
    frontend: Res<FrontEnd>,
    client: Option<Res<OnlineClient>>,
    state: Res<OnlineRaceState>,
    mut racers: OnlineRacerVisibilityQuery,
) {
    let local_name = client
        .as_ref()
        .and_then(|client| client.view().username.as_deref())
        .unwrap_or_default();
    let is_host = state
        .active_room
        .as_ref()
        .is_some_and(|room| room.host == local_name);
    for (entity, mut visibility) in &mut racers {
        *visibility = if frontend.page != Page::Race || !state.room_started {
            Visibility::Visible
        } else if is_host {
            if state.username_for_entity(entity).is_some() {
                Visibility::Visible
            } else {
                Visibility::Hidden
            }
        } else {
            Visibility::Hidden
        };
    }
}

fn bind_remote_slots(
    state: &mut OnlineRaceState,
    room: &RoomInfo,
    local_name: &str,
    racers: &mut Query<(Entity, &mut Racer), Without<PlayerRacer>>,
) {
    let mut usernames = room
        .players
        .iter()
        .map(|player| player.username.as_str())
        .filter(|username| *username != local_name)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    usernames.sort_unstable();
    if state.binding_room.as_deref() == Some(room.code.as_str()) && state.bound_users == usernames {
        return;
    }
    let mut candidates = racers
        .iter_mut()
        .map(|(entity, racer)| (racer.phase, entity))
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| left.0.total_cmp(&right.0));
    state.remote_slots = usernames
        .iter()
        .zip(candidates)
        .take(MAX_REMOTE_RACERS)
        .map(|(username, (_, entity))| (username.clone(), entity))
        .collect();
    state.binding_room = Some(room.code.clone());
    state.bound_users = usernames;
}

fn update_remote_visuals(
    time: Res<Time>,
    frontend: Res<FrontEnd>,
    state: Res<OnlineRaceState>,
    client: Option<Res<OnlineClient>>,
    track: Res<Track>,
    mut remotes: Query<(&mut Transform, &mut Visibility, &mut RemoteOnlineRacer)>,
) {
    if frontend.page != Page::Race || !state.room_started {
        return;
    }
    let now = time.elapsed_secs() - INTERPOLATION_DELAY;
    let is_host = client.as_ref().is_some_and(|client| {
        state
            .active_room
            .as_ref()
            .is_some_and(|room| client.view().username.as_deref() == Some(room.host.as_str()))
    });
    for (mut transform, mut visibility, racer) in &mut remotes {
        let pose = if is_host {
            racer.current
        } else {
            racer
                .previous
                .map(|previous| interpolate_pose(previous, racer.current, now, track.length))
                .unwrap_or(racer.current)
        };
        *visibility = Visibility::Visible;
        *transform = world_pose(&track, pose.distance, pose.lateral, pose.vertical);
        if time.elapsed_secs() - racer.last_seen > 3.0 {
            *visibility = Visibility::Hidden;
        }
    }
}

fn send_network_frame(
    time: Res<Time>,
    frontend: Res<FrontEnd>,
    actions: Res<FlightActions>,
    client: Option<Res<OnlineClient>>,
    mut state: ResMut<OnlineRaceState>,
    local: Query<(&Racer, &RacerStatus), With<PlayerRacer>>,
    rivals: Query<(Entity, &Racer), Without<PlayerRacer>>,
) {
    let Some(client) = client else { return };
    let view = client.view();
    let Some(room) = view.room.as_ref() else {
        return;
    };
    if frontend.page != Page::Race || view.status != OnlineStatus::InRoom || !state.room_started {
        state.accumulator = 0.0;
        return;
    }
    let dt = time.delta_secs().clamp(0.0, 0.1);
    state.accumulator += dt;
    if state.accumulator < SYNC_INTERVAL {
        return;
    }
    state.accumulator %= SYNC_INTERVAL;
    state.sequence = state.sequence.wrapping_add(1).max(1);
    let sequence = state.sequence;
    let weapon = actions
        .selected_weapon
        .map(weapon_code)
        .or_else(|| {
            local
                .single()
                .ok()
                .map(|(_, status)| weapon_code(status.selected_weapon))
        })
        .unwrap_or(0);
    let request = OnlineRequest::SendInput {
        seq: sequence,
        steer: actions.steer.clamp(-1.0, 1.0),
        lift: actions.lift.clamp(-1.0, 1.0),
        throttle: actions.throttle.clamp(-1.0, 1.0),
        boost: actions.boost_pressed,
        guard: actions.shield_pressed,
        fire: state.pending_fire || actions.fire_pressed,
        weapon: state.pending_weapon.unwrap_or(weapon),
    };
    let is_host = view.username.as_deref() == Some(room.host.as_str());
    if is_host {
        let local_name = view.username.as_deref().unwrap_or_default();
        let local_pose = local
            .single()
            .ok()
            .map(|(racer, _)| RacerSnapshot::from(racer));
        let remote_poses = rivals
            .iter()
            .filter_map(|(entity, racer)| {
                state
                    .username_for_entity(entity)
                    .map(|username| (username.to_owned(), RacerSnapshot::from(racer)))
            })
            .collect::<HashMap<_, _>>();
        let snapshots = local_pose.map_or_else(Vec::new, |pose| {
            compose_room_snapshot(room, local_name, pose, &remote_poses)
        });
        let _ = client.request(OnlineRequest::SendSnapshot {
            seq: sequence,
            riders: snapshots,
        });
    } else {
        let _ = client.request(request);
    }
    state.pending_fire = false;
    state.pending_weapon = None;
}

fn update_remote_snapshot(
    commands: &mut Commands,
    remotes: &mut Query<(Entity, &mut RemoteOnlineRacer)>,
    assets: &RemoteVisualAssets,
    track: &Track,
    snapshot: RemoteRider,
    sequence: u64,
    now: f32,
) {
    if let Some((_, mut remote)) = remotes
        .iter_mut()
        .find(|(_, remote)| remote.username == snapshot.username)
    {
        if sequence <= remote.last_sequence {
            return;
        }
        remote.previous = Some(remote.current);
        remote.current = pose_from_snapshot(&snapshot, now);
        remote.distance = remote.current.distance;
        remote.lateral = remote.current.lateral;
        remote.vertical = remote.current.vertical;
        remote.speed = snapshot.speed.clamp(0.0, REMOTE_SPEED_MAX);
        remote.lap = snapshot.lap.min(5);
        remote.last_sequence = sequence;
        remote.last_seen = now;
        return;
    }
    if remotes.iter().len() >= MAX_REMOTE_RACERS {
        return;
    }
    let color_index = username_color(&snapshot.username);
    let mut entity = commands.spawn((
        RemoteOnlineRacer {
            username: snapshot.username.clone(),
            distance: snapshot.distance,
            lateral: snapshot.lateral,
            vertical: snapshot.vertical,
            speed: snapshot.speed.clamp(0.0, REMOTE_SPEED_MAX),
            lap: snapshot.lap.min(5),
            previous: None,
            current: pose_from_snapshot(&snapshot, now),
            last_sequence: sequence,
            last_seen: now,
        },
        world_pose(
            track,
            snapshot.distance,
            snapshot.lateral,
            snapshot.vertical,
        ),
        Visibility::Visible,
        Name::new(format!("Online racer {}", snapshot.username)),
    ));
    entity.with_children(|parent| {
        parent.spawn((
            Mesh3d(assets.leaf.clone()),
            MeshMaterial3d(assets.leaves[color_index].clone()),
            Transform::from_scale(Vec3::new(1.75, 0.16, 3.35)),
        ));
        parent.spawn((
            Mesh3d(assets.rider.clone()),
            MeshMaterial3d(assets.outfits[color_index].clone()),
            Transform::from_xyz(0.0, 0.60, 0.10),
        ));
    });
}

fn clear_room_state(
    commands: &mut Commands,
    state: &mut OnlineRaceState,
    remotes: &mut Query<(Entity, &mut RemoteOnlineRacer)>,
) {
    clear_remote_entities(commands, remotes);
    state.active_room = None;
    state.room_started = false;
    state.started_room = None;
    state.remote_inputs.clear();
    state.remote_slots.clear();
    state.binding_room = None;
    state.bound_users.clear();
    state.last_snapshot_sequence.clear();
    state.remote_riders.clear();
    state.pending_fire = false;
    state.pending_weapon = None;
    state.accumulator = 0.0;
}

fn clear_remote_entities(
    commands: &mut Commands,
    remotes: &mut Query<(Entity, &mut RemoteOnlineRacer)>,
) {
    for (entity, _) in remotes.iter_mut() {
        commands.entity(entity).despawn();
    }
}

fn push_chat(chat: &mut VecDeque<String>, line: String) {
    chat.push_back(line.chars().take(300).collect());
    while chat.len() > MAX_CHAT_LINES {
        chat.pop_front();
    }
}

fn online_room_active(client: Option<Res<OnlineClient>>, state: Res<OnlineRaceState>) -> bool {
    client.is_some_and(|client| {
        client.view().status == OnlineStatus::InRoom
            && client.view().room.is_some()
            && state.room_started
    })
}

fn online_race_running(
    frontend: Res<FrontEnd>,
    state: Res<OnlineRaceState>,
    client: Option<Res<OnlineClient>>,
) -> bool {
    frontend.page == Page::Race
        && state.room_started
        && client.is_some_and(|client| {
            client.view().status == OnlineStatus::InRoom && client.view().room.is_some()
        })
}

fn valid_room(room: &RoomInfo) -> bool {
    (4..=12).contains(&room.code.len())
        && room.code.bytes().all(|byte| byte.is_ascii_alphanumeric())
        && (3..=24).contains(&room.host.len())
        && room
            .host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        && (2..=4).contains(&room.capacity)
        && [1, 3, 5].contains(&room.laps)
        && room.players.len() <= room.capacity as usize
        && room.players.iter().all(|player| {
            (3..=24).contains(&player.username.len())
                && player
                    .username
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        })
}

fn valid_snapshot(rider: &RemoteRider) -> bool {
    (3..=24).contains(&rider.username.len())
        && rider
            .username
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        && rider.distance.is_finite()
        && (0.0..=MAX_ROOM_DISTANCE).contains(&rider.distance)
        && rider.lateral.is_finite()
        && (-12.0..=12.0).contains(&rider.lateral)
        && rider.vertical.is_finite()
        && (0.0..=8.0).contains(&rider.vertical)
        && rider.speed.is_finite()
        && (0.0..=REMOTE_SPEED_MAX).contains(&rider.speed)
        && rider.lap <= 5
}

fn pose_from_snapshot(snapshot: &RemoteRider, at: f32) -> TimedPose {
    TimedPose {
        at,
        distance: snapshot.distance,
        lateral: snapshot.lateral.clamp(-MAX_LATERAL, MAX_LATERAL),
        vertical: snapshot.vertical.clamp(0.0, MAX_VERTICAL),
    }
}

fn world_pose(track: &Track, distance: f32, lateral: f32, vertical: f32) -> Transform {
    let sample = track.sample(distance);
    let center = sample.pos + sample.right * lateral + sample.up * (vertical + RIDER_HOVER_HEIGHT);
    Transform::from_translation(center).looking_to(sample.tangent, sample.up)
}

fn interpolate_pose(
    previous: TimedPose,
    current: TimedPose,
    at: f32,
    track_length: f32,
) -> TimedPose {
    let span = (current.at - previous.at).max(0.001);
    let alpha = ((at - previous.at) / span).clamp(0.0, 1.0);
    let distance_delta = signed_track_delta(previous.distance, current.distance, track_length);
    TimedPose {
        at,
        distance: (previous.distance + distance_delta * alpha).rem_euclid(track_length),
        lateral: previous
            .lateral
            .lerp(current.lateral, alpha)
            .clamp(-MAX_LATERAL, MAX_LATERAL),
        vertical: previous
            .vertical
            .lerp(current.vertical, alpha)
            .clamp(0.0, MAX_VERTICAL),
    }
}

fn weapon_code(weapon: WeaponKind) -> u8 {
    match weapon {
        WeaponKind::AcornBolt => 0,
        WeaponKind::ThornMine => 1,
        WeaponKind::PollenPulse => 2,
    }
}

fn weapon_from_code(weapon: u8) -> WeaponKind {
    match weapon {
        1 => WeaponKind::ThornMine,
        2 => WeaponKind::PollenPulse,
        _ => WeaponKind::AcornBolt,
    }
}

#[derive(Clone, Copy, Debug)]
struct RacerSnapshot {
    distance: f32,
    lateral: f32,
    vertical: f32,
    speed: f32,
    lap: u32,
}

impl From<&Racer> for RacerSnapshot {
    fn from(racer: &Racer) -> Self {
        Self {
            distance: finite(racer.distance.max(0.0)).min(MAX_ROOM_DISTANCE),
            lateral: finite(racer.lateral).clamp(-MAX_LATERAL, MAX_LATERAL),
            vertical: finite(racer.vertical).clamp(0.0, MAX_VERTICAL),
            speed: finite(racer.speed).clamp(0.0, REMOTE_SPEED_MAX),
            lap: racer.lap.min(5),
        }
    }
}

fn compose_room_snapshot(
    room: &RoomInfo,
    local_name: &str,
    local_pose: RacerSnapshot,
    remote_poses: &HashMap<String, RacerSnapshot>,
) -> Vec<RemoteRider> {
    let mut riders = Vec::with_capacity(room.capacity as usize);
    if room
        .players
        .iter()
        .any(|player| player.username == local_name)
    {
        riders.push(remote_rider(local_name, local_pose, room.laps));
    }
    for player in &room.players {
        if riders.len() >= room.capacity as usize {
            break;
        }
        if player.username == local_name {
            continue;
        }
        if let Some(pose) = remote_poses.get(&player.username) {
            riders.push(remote_rider(&player.username, *pose, room.laps));
        }
    }
    riders
}

fn remote_rider(username: &str, pose: RacerSnapshot, laps: u8) -> RemoteRider {
    RemoteRider {
        username: username.to_owned(),
        distance: pose.distance,
        lateral: pose.lateral,
        vertical: pose.vertical,
        speed: pose.speed,
        lap: pose.lap.min(u32::from(laps)),
    }
}

fn username_color(username: &str) -> usize {
    username.bytes().fold(0_u32, |hash, byte| {
        hash.wrapping_mul(31).wrapping_add(u32::from(byte))
    }) as usize
        % 4
}

fn finite(value: f32) -> f32 {
    if value.is_finite() { value } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::online::RoomPlayer;

    fn rider(distance: f32, lateral: f32, vertical: f32) -> RemoteRider {
        RemoteRider {
            username: "RaceFriend".into(),
            distance,
            lateral,
            vertical,
            speed: 42.0,
            lap: 1,
        }
    }

    fn room(capacity: u8) -> RoomInfo {
        RoomInfo {
            code: "ABC12345".into(),
            name: "Race room".into(),
            host: "host".into(),
            players: vec![
                RoomPlayer {
                    username: "host".into(),
                    ready: true,
                },
                RoomPlayer {
                    username: "guest1".into(),
                    ready: true,
                },
                RoomPlayer {
                    username: "guest2".into(),
                    ready: true,
                },
                RoomPlayer {
                    username: "guest3".into(),
                    ready: true,
                },
            ],
            capacity,
            laps: 3,
            public: true,
            started: true,
        }
    }

    #[test]
    fn snapshot_rejects_nonfinite_and_out_of_course_values() {
        assert!(valid_snapshot(&rider(20.0, 0.0, 2.0)));
        assert!(!valid_snapshot(&rider(f32::NAN, 0.0, 0.0)));
        assert!(!valid_snapshot(&rider(20.0, MAX_LATERAL * 2.0, 0.0)));
        assert!(!valid_snapshot(&rider(20.0, 0.0, MAX_VERTICAL + 3.0)));
    }

    #[test]
    fn interpolation_takes_short_path_across_finish_line() {
        let previous = TimedPose {
            at: 1.0,
            distance: 995.0,
            lateral: -2.0,
            vertical: 1.0,
        };
        let current = TimedPose {
            at: 1.05,
            distance: 5.0,
            lateral: 2.0,
            vertical: 3.0,
        };
        let middle = interpolate_pose(previous, current, 1.025, 1_000.0);
        assert!((middle.distance - 1_000.0).abs() < 0.01 || middle.distance < 0.01);
        assert!((middle.lateral - 0.0).abs() < 0.001);
        assert!((middle.vertical - 2.0).abs() < 0.001);
    }

    #[test]
    fn chat_history_has_hard_cap_and_truncates_lines() {
        let mut chat = VecDeque::new();
        for index in 0..20 {
            push_chat(&mut chat, format!("Player: {index}"));
        }
        assert_eq!(chat.len(), MAX_CHAT_LINES);
        assert_eq!(chat.front().map(String::as_str), Some("Player: 8"));
        push_chat(&mut chat, "x".repeat(400));
        assert_eq!(chat.back().map(String::len), Some(300));
    }

    #[test]
    fn host_snapshot_contains_room_members_only_and_obeys_capacity() {
        let room = room(2);
        let local = RacerSnapshot {
            distance: 100.0,
            lateral: 0.0,
            vertical: 1.0,
            speed: 55.0,
            lap: 4,
        };
        let remote = HashMap::from([
            (
                "guest1".into(),
                RacerSnapshot {
                    distance: 120.0,
                    lateral: 2.0,
                    vertical: 0.0,
                    speed: 50.0,
                    lap: 2,
                },
            ),
            (
                "stranger".into(),
                RacerSnapshot {
                    distance: 130.0,
                    lateral: -2.0,
                    vertical: 0.0,
                    speed: 50.0,
                    lap: 0,
                },
            ),
        ]);
        let snapshot = compose_room_snapshot(&room, "host", local, &remote);
        assert_eq!(snapshot.len(), 2);
        assert_eq!(snapshot[0].username, "host");
        assert_eq!(snapshot[0].lap, 3);
        assert_eq!(snapshot[1].username, "guest1");
        assert!(snapshot.iter().all(|rider| rider.username != "stranger"));
    }

    #[test]
    fn only_fresh_room_member_input_controls_an_assigned_racer() {
        let entity = Entity::from_bits(17);
        let mut state = OnlineRaceState::default();
        state.remote_slots.insert("guest1".into(), entity);
        state.remote_inputs.insert(
            "guest1".into(),
            OnlineRemoteInput {
                steer: 0.75,
                sequence: 9,
                received_at: 10.0,
                ..default()
            },
        );
        assert!(state.controls_entity(entity));
        assert_eq!(state.input_for_entity(entity, 10.2).unwrap().steer, 0.75);
        assert!(state.input_for_entity(entity, 10.4).is_none());
        assert!(!state.controls_entity(Entity::from_bits(18)));
    }
}
