use bevy::ecs::system::SystemParam;
use bevy::prelude::*;

use crate::audio::AudioCue;
use crate::mechanics::{FlightActions, RacerStatus, WeaponKind, apply_hit, signed_track_delta};
use crate::online_race::OnlineRaceState;
use crate::race::{PlayerRacer, RIDER_HOVER_HEIGHT, RacePhase, RaceState, Racer};
use crate::screens::{FrontEnd, Page};
use crate::track::Track;

pub const DASH_COST: f32 = 25.0;
pub const DASH_DURATION: f32 = 1.25;
pub const DASH_COOLDOWN: f32 = 3.5;
pub const GUARD_COST: f32 = 20.0;
pub const GUARD_DURATION: f32 = 1.7;
pub const GUARD_COOLDOWN: f32 = 4.5;

const BOLT_RANGE_SECONDS: f32 = 1.7;
const MINE_LIFETIME: f32 = 7.5;
const MINE_ARM_SECONDS: f32 = 0.24;
const PULSE_RADIUS: f32 = 12.0;

pub const fn weapon_cost(weapon: WeaponKind) -> f32 {
    match weapon {
        WeaponKind::AcornBolt => 16.0,
        WeaponKind::ThornMine => 22.0,
        WeaponKind::PollenPulse => 30.0,
    }
}

const fn weapon_cooldown(weapon: WeaponKind) -> f32 {
    match weapon {
        WeaponKind::AcornBolt => 1.0,
        WeaponKind::ThornMine => 2.25,
        WeaponKind::PollenPulse => 2.8,
    }
}

pub struct CombatPlugin;

impl Plugin for CombatPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Startup, prepare_visuals)
            .add_systems(Update, use_actions.in_set(RacePhase::Actions))
            .add_systems(Update, advance_combat.in_set(RacePhase::Projectiles));
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Bolt { speed: f32 },
    Mine,
    Pulse,
    Guard,
    Dash,
    Impact,
}

#[derive(Component)]
struct CombatEffect {
    owner: Entity,
    run: u64,
    kind: Kind,
    position: FlightPosition,
    age: f32,
    remaining: f32,
}

#[derive(Clone, Copy)]
struct FlightPosition {
    distance: f32,
    lateral: f32,
    vertical: f32,
}

impl From<&Racer> for FlightPosition {
    fn from(racer: &Racer) -> Self {
        Self {
            distance: racer.distance,
            lateral: racer.lateral,
            vertical: racer.vertical,
        }
    }
}

impl FlightPosition {
    fn transform(self, track: &Track) -> Transform {
        let sample = track.sample(self.distance);
        let center = sample.pos
            + sample.right * self.lateral
            + sample.up * (self.vertical + RIDER_HOVER_HEIGHT);
        Transform::from_translation(center).looking_to(sample.tangent, sample.up)
    }
}

#[derive(Resource)]
struct Visuals {
    orb: Handle<Mesh>,
    ring: Handle<Mesh>,
    cyan: Handle<StandardMaterial>,
    amber: Handle<StandardMaterial>,
    magenta: Handle<StandardMaterial>,
    green: Handle<StandardMaterial>,
    pale: Handle<StandardMaterial>,
}

fn prepare_visuals(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let mut tint = |r, g, b| {
        materials.add(StandardMaterial {
            base_color: Color::srgb(r, g, b),
            unlit: true,
            ..default()
        })
    };
    commands.insert_resource(Visuals {
        orb: meshes.add(Sphere::new(1.0).mesh().uv(12, 8)),
        ring: meshes.add(Torus::new(0.89, 1.0)),
        cyan: tint(0.29, 0.89, 1.0),
        amber: tint(1.0, 0.60, 0.18),
        magenta: tint(0.86, 0.22, 0.66),
        green: tint(0.48, 1.0, 0.47),
        pale: tint(1.0, 0.96, 0.68),
    });
}

impl CombatEffect {
    fn spawn(self, commands: &mut Commands, visuals: &Visuals, track: &Track) {
        let (mesh, material) = match self.kind {
            Kind::Bolt { .. } => (&visuals.orb, &visuals.amber),
            Kind::Mine => (&visuals.orb, &visuals.magenta),
            Kind::Pulse => (&visuals.ring, &visuals.pale),
            Kind::Guard => (&visuals.ring, &visuals.green),
            Kind::Dash => (&visuals.ring, &visuals.cyan),
            Kind::Impact => (&visuals.ring, &visuals.amber),
        };
        let transform = self.visual_transform(track);
        commands.spawn((
            self,
            Mesh3d(mesh.clone()),
            MeshMaterial3d(material.clone()),
            transform,
        ));
    }

    fn visual_transform(&self, track: &Track) -> Transform {
        let mut transform = self.position.transform(track);
        match self.kind {
            Kind::Bolt { .. } => transform.scale = Vec3::new(0.44, 0.44, 1.35),
            Kind::Mine => {
                let scale = if self.age < MINE_ARM_SECONDS {
                    0.50
                } else {
                    0.90 + 0.11 * (self.age * 8.0).sin()
                };
                transform.scale = Vec3::new(scale, 0.55 * scale, scale);
            }
            Kind::Pulse => {
                let progress = (self.age / 0.36).clamp(0.0, 1.0);
                let radius = 1.25 + (PULSE_RADIUS - 1.25) * (1.0 - (1.0 - progress).powi(2));
                transform.scale = Vec3::new(radius, 0.75, radius);
            }
            Kind::Guard => {
                transform.translation += *transform.up() * 0.9;
                transform.rotate_local_z(0.32);
                transform.scale = Vec3::new(2.0, 0.65, 2.7);
            }
            Kind::Dash => {
                transform.translation += *transform.back() * 2.8 + *transform.up() * 0.4;
                transform.rotate_local_x(std::f32::consts::FRAC_PI_2);
                transform.scale = Vec3::splat(0.9 + 0.45 * (self.age * 18.0).sin().abs());
            }
            Kind::Impact => {
                let scale = 0.65 + 3.0 * (self.age / 0.23).clamp(0.0, 1.0);
                transform.scale = Vec3::new(scale, 0.65, scale);
            }
        }
        transform
    }
}

#[derive(SystemParam)]
struct CombatScene<'w> {
    track: Res<'w, Track>,
    race: Res<'w, RaceState>,
    frontend: Res<'w, FrontEnd>,
    time: Res<'w, Time>,
    visuals: Res<'w, Visuals>,
}

impl CombatScene<'_> {
    fn running(&self) -> bool {
        self.frontend.page == Page::Race && !self.race.finished
    }

    fn delta(&self) -> f32 {
        self.time.delta_secs().min(0.05)
    }

    fn spawn(
        &self,
        commands: &mut Commands,
        owner: Entity,
        kind: Kind,
        position: FlightPosition,
        remaining: f32,
    ) {
        CombatEffect {
            owner,
            kind,
            position,
            run: self.race.run_id,
            age: 0.0,
            remaining,
        }
        .spawn(commands, &self.visuals, &self.track);
    }
}

#[derive(Default)]
struct Actions {
    boost: bool,
    guard: bool,
    fire: bool,
}

fn use_actions(
    mut commands: Commands,
    mut audio: MessageWriter<AudioCue>,
    scene: CombatScene,
    input: Res<FlightActions>,
    online: Option<Res<OnlineRaceState>>,
    mut racers: Query<(Entity, &Racer, &mut RacerStatus, Has<PlayerRacer>)>,
    effects: Query<&CombatEffect>,
) {
    if !scene.running() {
        return;
    }
    let positions: Vec<_> = racers
        .iter()
        .map(|(entity, racer, _, _)| (entity, FlightPosition::from(racer)))
        .collect();

    for (entity, racer, mut status, is_player) in &mut racers {
        let position = FlightPosition::from(racer);
        let online_control = online
            .as_deref()
            .is_some_and(|state| state.controls_entity(entity));
        let remote_input = online
            .as_deref()
            .and_then(|state| state.input_for_entity(entity, scene.time.elapsed_secs()));
        let actions = if is_player {
            if let Some(weapon) = input.selected_weapon {
                status.selected_weapon = weapon;
            } else if input.next_weapon_pressed {
                status.selected_weapon = status.selected_weapon.next();
            }
            Actions {
                boost: input.boost_pressed,
                guard: input.shield_pressed,
                fire: input.fire_pressed,
            }
        } else if let Some(remote_input) = remote_input {
            status.selected_weapon = remote_input.selected_weapon();
            Actions {
                boost: remote_input.boost,
                guard: remote_input.guard,
                fire: remote_input.fire,
            }
        } else if online_control {
            Actions::default()
        } else {
            choose_ai_actions(entity, racer, &mut status, &positions, &effects, &scene)
        };
        if actions.boost && spend_energy(&mut status, DASH_COST, |status| status.boost_cooldown) {
            status.boost_remaining = DASH_DURATION;
            status.boost_cooldown = DASH_COOLDOWN;
            notify(&mut status, "Gust dash!");
            scene.spawn(&mut commands, entity, Kind::Dash, position, DASH_DURATION);
            if is_player || online_control {
                audio.write(AudioCue::Boost);
            }
        }
        if actions.guard && spend_energy(&mut status, GUARD_COST, |status| status.shield_cooldown) {
            status.shield_remaining = GUARD_DURATION;
            status.shield_cooldown = GUARD_COOLDOWN;
            notify(&mut status, "Bark guard ready");
            scene.spawn(&mut commands, entity, Kind::Guard, position, GUARD_DURATION);
            if is_player || online_control {
                audio.write(AudioCue::Guard);
            }
        }

        let weapon = status.selected_weapon;
        if actions.fire
            && spend_energy(&mut status, weapon_cost(weapon), |status| {
                status.weapon_cooldown
            })
        {
            status.weapon_cooldown = weapon_cooldown(weapon);
            notify(&mut status, weapon.label());
            let mut origin = position;
            let (kind, lifetime) = match weapon {
                WeaponKind::AcornBolt => {
                    origin.distance += 4.5;
                    (
                        Kind::Bolt {
                            speed: racer.speed + 52.0,
                        },
                        BOLT_RANGE_SECONDS,
                    )
                }
                WeaponKind::ThornMine => {
                    origin.distance -= 5.0;
                    (Kind::Mine, MINE_LIFETIME)
                }
                WeaponKind::PollenPulse => (Kind::Pulse, 0.36),
            };
            scene.spawn(&mut commands, entity, kind, origin, lifetime);
            if is_player || online_control {
                audio.write(match weapon {
                    WeaponKind::AcornBolt => AudioCue::AcornBolt,
                    WeaponKind::ThornMine => AudioCue::ThornMine,
                    WeaponKind::PollenPulse => AudioCue::PollenPulse,
                });
            }
        }
    }
}

fn spend_energy(
    status: &mut RacerStatus,
    cost: f32,
    cooldown: impl FnOnce(&RacerStatus) -> f32,
) -> bool {
    if cooldown(status) > 0.0 {
        return false;
    }
    if status.energy < cost {
        notify(status, "Not enough flight energy");
        return false;
    }
    status.energy -= cost;
    true
}

fn notify(status: &mut RacerStatus, notice: &'static str) {
    status.notice = notice;
    status.notice_remaining = 1.35;
}

fn choose_ai_actions(
    entity: Entity,
    racer: &Racer,
    status: &mut RacerStatus,
    positions: &[(Entity, FlightPosition)],
    effects: &Query<&CombatEffect>,
    scene: &CombatScene,
) -> Actions {
    let clock = scene.race.elapsed + racer.phase;
    if (clock / 0.55).floor() == ((clock - scene.delta()) / 0.55).floor() {
        return Actions::default();
    }

    let position = FlightPosition::from(racer);
    let delta = |other: FlightPosition| {
        signed_track_delta(position.distance, other.distance, scene.track.length)
    };
    let aligned = |other: FlightPosition| {
        (position.lateral - other.lateral).abs() < 2.5
            && (position.vertical - other.vertical).abs() < 1.65
    };
    let guard = effects.iter().any(|effect| {
        effect.run == scene.race.run_id
            && effect.owner != entity
            && aligned(effect.position)
            && match effect.kind {
                Kind::Bolt { .. } => (-30.0..=0.0).contains(&delta(effect.position)),
                Kind::Mine => (0.0..=25.0).contains(&delta(effect.position)),
                _ => false,
            }
    }) && status.shield_cooldown <= 0.0
        && status.energy >= GUARD_COST;
    let can_use = |weapon| status.weapon_cooldown <= 0.0 && status.energy >= weapon_cost(weapon);
    let nearby = |test: &dyn Fn(FlightPosition) -> bool| {
        positions
            .iter()
            .any(|&(other, target)| other != entity && test(target))
    };
    let weapon = if can_use(WeaponKind::PollenPulse)
        && nearby(&|target| pulse_reaches(position, target, scene.track.length))
    {
        Some(WeaponKind::PollenPulse)
    } else if can_use(WeaponKind::ThornMine)
        && nearby(&|target| aligned(target) && (-29.0..=-13.0).contains(&delta(target)))
    {
        Some(WeaponKind::ThornMine)
    } else if can_use(WeaponKind::AcornBolt)
        && nearby(&|target| aligned(target) && (8.0..=58.0).contains(&delta(target)))
    {
        Some(WeaponKind::AcornBolt)
    } else {
        None
    };
    if let Some(weapon) = weapon {
        status.selected_weapon = weapon;
    }
    Actions {
        guard,
        fire: !guard && weapon.is_some(),
        boost: !guard
            && weapon.is_none()
            && status.energy >= 48.0
            && (clock / 3.6).floor() > ((clock - 0.55) / 3.6).floor(),
    }
}

#[derive(Clone, Copy)]
struct Impact {
    speed_loss: f32,
    slow_seconds: f32,
    lateral_push: f32,
    label: &'static str,
}

struct Contact {
    entity: Entity,
    fraction: f32,
    position: FlightPosition,
}

fn advance_combat(
    mut commands: Commands,
    scene: CombatScene,
    mut effects: Query<(Entity, &mut CombatEffect, &mut Transform)>,
    mut racers: Query<(Entity, &mut Racer, &mut RacerStatus)>,
) {
    let dt = scene.delta();
    for (entity, mut effect, mut transform) in &mut effects {
        if effect.run != scene.race.run_id {
            commands.entity(entity).despawn();
            continue;
        }
        if scene.race.finished {
            commands.entity(entity).despawn();
            continue;
        }
        if !scene.running() || dt <= 0.0 {
            continue;
        }

        let span = dt.min(effect.remaining);
        let previous = effect.position;
        let age = effect.age;
        effect.age += span;
        effect.remaining -= span;
        if let Kind::Bolt { speed } = effect.kind {
            effect.position.distance += speed * span;
        } else if matches!(effect.kind, Kind::Guard | Kind::Dash) {
            let Ok((_, owner, status)) = racers.get(effect.owner) else {
                commands.entity(entity).despawn();
                continue;
            };
            let active = if matches!(effect.kind, Kind::Guard) {
                status.shield_remaining > 0.0
            } else {
                status.boost_remaining > 0.0
            };
            if !active {
                commands.entity(entity).despawn();
                continue;
            }
            effect.position = FlightPosition::from(owner);
        }

        let mut spent = false;
        if matches!(effect.kind, Kind::Pulse) && age == 0.0 {
            let mut contacts = Vec::new();
            for (target, racer, _) in racers.iter() {
                let position = FlightPosition::from(racer);
                if target != effect.owner
                    && pulse_reaches(effect.position, position, scene.track.length)
                {
                    contacts.push((target, position));
                }
            }
            for (target, position) in contacts {
                resolve_contact(
                    &mut commands,
                    &scene,
                    &mut racers,
                    &effect,
                    target,
                    position,
                );
            }
        } else if matches!(effect.kind, Kind::Bolt { .. } | Kind::Mine) {
            let contact = racers
                .iter()
                .filter_map(|(target, racer, status)| {
                    if target == effect.owner {
                        return None;
                    }
                    let armed_from = match effect.kind {
                        Kind::Mine => (MINE_ARM_SECONDS - age).max(0.0) / span,
                        _ => 0.0,
                    };
                    if armed_from > 1.0 {
                        return None;
                    }
                    let position = FlightPosition::from(racer);
                    let radius = if matches!(effect.kind, Kind::Mine) {
                        2.5
                    } else {
                        1.8
                    };
                    if (position.lateral - previous.lateral).abs() > radius
                        || (position.vertical - previous.vertical).abs() > 1.6
                    {
                        return None;
                    }
                    sweep_contact(
                        previous.distance,
                        effect.position.distance,
                        status.previous_distance,
                        status.previous_distance
                            + (position.distance - status.previous_distance) * (span / dt),
                        scene.track.length,
                        radius,
                        armed_from,
                    )
                    .map(|fraction| Contact {
                        entity: target,
                        fraction,
                        position,
                    })
                })
                .min_by(|a, b| {
                    a.fraction
                        .total_cmp(&b.fraction)
                        .then_with(|| a.entity.cmp(&b.entity))
                });
            if let Some(contact) = contact {
                resolve_contact(
                    &mut commands,
                    &scene,
                    &mut racers,
                    &effect,
                    contact.entity,
                    contact.position,
                );
                spent = true;
            }
        }

        if spent || effect.remaining <= 0.0 {
            commands.entity(entity).despawn();
        } else {
            *transform = effect.visual_transform(&scene.track);
        }
    }
}

fn pulse_reaches(center: FlightPosition, target: FlightPosition, track_length: f32) -> bool {
    let longitudinal = signed_track_delta(center.distance, target.distance, track_length);
    let lateral = center.lateral - target.lateral;
    let vertical = center.vertical - target.vertical;
    Vec3::new(lateral, 3.0 * vertical, longitudinal).length_squared() <= PULSE_RADIUS * PULSE_RADIUS
}

// Intersect relative travel with a contact interval on the closed course.
fn sweep_contact(
    effect_previous: f32,
    effect_current: f32,
    rider_previous: f32,
    rider_current: f32,
    length: f32,
    radius: f32,
    active_from: f32,
) -> Option<f32> {
    let start = signed_track_delta(effect_previous, rider_previous, length);
    let change = (rider_current - rider_previous) - (effect_current - effect_previous);
    if change.abs() <= f32::EPSILON {
        return (start.abs() <= radius).then_some(active_from);
    }
    let entry = (-radius - start) / change;
    let exit = (radius - start) / change;
    let first = entry.min(exit).max(active_from);
    (first <= entry.max(exit).min(1.0)).then_some(first)
}

fn resolve_contact(
    commands: &mut Commands,
    scene: &CombatScene,
    racers: &mut Query<(Entity, &mut Racer, &mut RacerStatus)>,
    effect: &CombatEffect,
    target: Entity,
    position: FlightPosition,
) {
    let impact = match effect.kind {
        Kind::Bolt { .. } => Impact {
            speed_loss: 13.0,
            slow_seconds: 0.7,
            lateral_push: 1.8,
            label: "Acorn bolt hit",
        },
        Kind::Mine => Impact {
            speed_loss: 18.0,
            slow_seconds: 1.25,
            lateral_push: 2.6,
            label: "Thorn mine hit",
        },
        Kind::Pulse => Impact {
            speed_loss: 8.0,
            slow_seconds: 0.55,
            lateral_push: 3.2,
            label: "Pollen pulse hit",
        },
        _ => return,
    };
    let Ok((_, mut racer, mut status)) = racers.get_mut(target) else {
        return;
    };
    let direction = if position.lateral < effect.position.lateral {
        -1.0
    } else {
        1.0
    };
    let guarded = status.shield_remaining > 0.0 && status.hit_recovery <= 0.0;
    let hit = apply_hit(
        &mut racer,
        &mut status,
        impact.speed_loss,
        impact.slow_seconds,
        impact.lateral_push * direction,
        impact.label,
    );
    if hit || guarded {
        scene.spawn(commands, effect.owner, Kind::Impact, position, 0.23);
    }
    if hit && let Ok((_, _, mut owner)) = racers.get_mut(effect.owner) {
        owner.hits_dealt += 1;
        notify(&mut owner, "Gadget hit!");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::track::TrackSample;
    use std::time::Duration;

    fn spawn_test_racer(world: &mut World, distance: f32, shield_remaining: f32) -> Entity {
        world
            .spawn((
                Racer {
                    name: "Test rider",
                    distance,
                    lateral: 0.0,
                    vertical: 0.0,
                    speed: 40.0,
                    target_lateral: 0.0,
                    target_vertical: 0.0,
                    max_speed: 70.0,
                    phase: 0.0,
                    lap: 0,
                },
                RacerStatus {
                    previous_distance: distance,
                    shield_remaining,
                    ..default()
                },
            ))
            .id()
    }

    #[test]
    fn projectiles_freeze_on_pause_and_guard_blocks_the_impact() {
        let mut app = App::new();
        let mut clock = Time::<()>::default();
        clock.advance_by(Duration::from_secs_f32(0.05));
        let frontend = FrontEnd {
            page: Page::Pause,
            ..default()
        };
        app.insert_resource(frontend)
            .insert_resource(clock)
            .init_resource::<RaceState>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .insert_resource(Track {
                length: 1000.0,
                samples: vec![TrackSample {
                    pos: Vec3::ZERO,
                    tangent: Vec3::NEG_Z,
                    right: Vec3::X,
                    up: Vec3::Y,
                }],
            })
            .add_systems(Startup, prepare_visuals)
            .add_systems(Update, advance_combat);
        let owner = spawn_test_racer(app.world_mut(), 0.0, 0.0);
        let target = spawn_test_racer(app.world_mut(), 6.0, 1.0);
        let bolt = app
            .world_mut()
            .spawn((
                CombatEffect {
                    owner,
                    run: 0,
                    kind: Kind::Bolt { speed: 120.0 },
                    position: FlightPosition {
                        distance: 0.0,
                        lateral: 0.0,
                        vertical: 0.0,
                    },
                    age: 0.0,
                    remaining: 1.0,
                },
                Transform::default(),
            ))
            .id();
        app.update();
        assert_eq!(app.world().get::<CombatEffect>(bolt).unwrap().age, 0.0);

        app.world_mut().resource_mut::<FrontEnd>().page = Page::Race;
        app.update();
        assert!(app.world().get_entity(bolt).is_err());
        assert_eq!(app.world().get::<Racer>(target).unwrap().speed, 40.0);
        assert_eq!(
            app.world().get::<RacerStatus>(target).unwrap().hits_taken,
            0
        );
        assert_eq!(app.world().get::<RacerStatus>(owner).unwrap().hits_dealt, 0);
        assert!(
            app.world()
                .get::<RacerStatus>(target)
                .unwrap()
                .notice
                .contains("blocked")
        );
    }

    #[test]
    fn fast_bolt_intercepts_moving_target_across_lap_seam() {
        let fraction = sweep_contact(994.0, 1007.0, 2.0, 5.0, 1000.0, 1.0, 0.0);
        assert!(fraction.is_some_and(|t| (t - 0.7).abs() < 0.0001));
    }

    #[test]
    fn mine_cannot_hit_a_target_that_has_left_before_arming() {
        assert_eq!(
            sweep_contact(30.0, 30.0, 26.0, 40.0, 1000.0, 2.0, 0.7),
            None
        );
        assert!(sweep_contact(30.0, 30.0, 26.0, 40.0, 1000.0, 2.0, 0.3).is_some());
    }

    #[test]
    fn cooldown_and_empty_energy_prevent_spending() {
        let mut status = RacerStatus {
            energy: 20.0,
            weapon_cooldown: 0.5,
            ..default()
        };
        assert!(!spend_energy(&mut status, 16.0, |s| s.weapon_cooldown));
        status.weapon_cooldown = 0.0;
        assert!(!spend_energy(&mut status, 30.0, |s| s.weapon_cooldown));
        assert_eq!(status.energy, 20.0);
        assert!(spend_energy(&mut status, 16.0, |s| s.weapon_cooldown));
        assert_eq!(status.energy, 4.0);
    }

    #[test]
    fn pollen_pulse_uses_a_local_spherical_range() {
        let origin = FlightPosition {
            distance: 995.0,
            lateral: 0.0,
            vertical: 0.0,
        };
        let inside_across_seam = FlightPosition {
            distance: 4.0,
            lateral: 4.0,
            vertical: 0.0,
        };
        let outside_lateral = FlightPosition {
            distance: 0.0,
            lateral: 13.0,
            vertical: 0.0,
        };
        let outside_vertical = FlightPosition {
            distance: 0.0,
            lateral: 0.0,
            vertical: 4.1,
        };

        assert!(pulse_reaches(origin, inside_across_seam, 1000.0));
        assert!(!pulse_reaches(origin, outside_lateral, 1000.0));
        assert!(!pulse_reaches(origin, outside_vertical, 1000.0));
    }
}
