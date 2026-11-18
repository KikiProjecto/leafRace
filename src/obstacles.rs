use std::collections::HashMap;
use std::f32::consts::TAU;

use bevy::prelude::*;

use crate::audio::AudioCue;
use crate::mechanics::{RacerStatus, apply_hit, crossed_distance, signed_track_delta};
use crate::race::{PlayerRacer, RIDER_HOVER_HEIGHT, RacePhase, RaceState, Racer};
use crate::screens::{FrontEnd, Page};
use crate::track::{Track, WIDTH};

const WARNING_RANGE: f32 = 160.0;
const RACER_PADDING: Vec3 = Vec3::new(1.0, 1.15, 0.52);

pub struct ObstaclePlugin;

impl Plugin for ObstaclePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<HazardWarning>()
            .add_systems(Startup, spawn_hazards)
            .add_systems(Update, step_hazards.in_set(RacePhase::Hazards));
    }
}

#[derive(Resource)]
pub struct ObstacleField {
    length: f32,
    hazards: Vec<Hazard>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HazardForecast {
    pub ahead: f32,
    pub lateral: f32,
    pub vertical: f32,
    pub half_width: f32,
    pub half_height: f32,
    pub active: bool,
    pub label: &'static str,
    pub advice: &'static str,
}

impl ObstacleField {
    pub fn forecast(
        &self,
        distance: f32,
        speed: f32,
        elapsed: f32,
        lookahead: f32,
    ) -> Option<HazardForecast> {
        self.hazards
            .iter()
            .filter_map(|hazard| {
                let ahead = (hazard.distance - distance).rem_euclid(self.length);
                (ahead <= lookahead).then_some((ahead, hazard))
            })
            .min_by(|(left, _), (right, _)| left.total_cmp(right))
            .map(|(ahead, hazard)| {
                let pose = hazard.pose(elapsed + ahead / speed.max(18.0));
                HazardForecast {
                    ahead,
                    lateral: pose.center.y,
                    vertical: pose.center.z,
                    half_width: pose.half.y,
                    half_height: pose.half.z,
                    active: pose.active,
                    label: hazard.kind.label(),
                    advice: hazard.kind.advice(),
                }
            })
    }
}

#[derive(Resource, Default)]
pub struct HazardWarning {
    pub next: Option<HazardForecast>,
}

#[derive(Debug, Clone, Copy)]
enum HazardKind {
    RollingBurr,
    RisingRoot,
    HangingSeed,
    PollenBloom,
}

impl HazardKind {
    fn label(self) -> &'static str {
        match self {
            Self::RollingBurr => "Rolling burr",
            Self::RisingRoot => "Rising root",
            Self::HangingSeed => "Hanging seed",
            Self::PollenBloom => "Pollen bloom",
        }
    }

    fn advice(self) -> &'static str {
        match self {
            Self::RollingBurr => "Rise above it or take an outer lane",
            Self::RisingRoot => "Fly over it or take the opposite lane",
            Self::HangingSeed => "Duck underneath or pass beside it",
            Self::PollenBloom => "Veer away from the ring",
        }
    }

    fn hit_notice(self) -> &'static str {
        match self {
            Self::RollingBurr => "Rolling burr knocked you off line",
            Self::RisingRoot => "Rising root clipped your leaf",
            Self::HangingSeed => "Hanging seed batted your leaf aside",
            Self::PollenBloom => "Pollen burst slowed you down",
        }
    }

    fn color(self) -> Color {
        match self {
            Self::RollingBurr => Color::srgb(0.96, 0.55, 0.24),
            Self::RisingRoot => Color::srgb(0.52, 0.31, 0.17),
            Self::HangingSeed => Color::srgb(0.42, 0.77, 0.93),
            Self::PollenBloom => Color::srgb(0.95, 0.59, 0.86),
        }
    }

    fn impact(self) -> (f32, f32, f32) {
        match self {
            Self::RollingBurr => (19.0, 1.05, 3.0),
            Self::RisingRoot => (14.0, 0.85, 1.8),
            Self::HangingSeed => (17.0, 0.95, 2.6),
            Self::PollenBloom => (10.0, 1.40, 2.0),
        }
    }
}

#[derive(Clone, Copy)]
struct Hazard {
    kind: HazardKind,
    distance: f32,
    lane: f32,
    phase: f32,
}

/// Coordinates are track distance, lateral offset and vertical offset above racer hover height.
#[derive(Clone, Copy)]
struct HazardPose {
    center: Vec3,
    half: Vec3,
    active: bool,
}

impl Hazard {
    fn pose(self, elapsed: f32) -> HazardPose {
        let time = elapsed + self.phase;
        let (lateral, vertical, half, active) = match self.kind {
            HazardKind::RollingBurr => (
                self.lane + (time * 1.25).sin() * 5.0,
                1.0,
                Vec3::splat(1.42),
                true,
            ),
            HazardKind::RisingRoot => {
                let extension = ((time * 1.8).cos() * 0.5 + 0.5).powi(2);
                let height = 0.08 + extension * 3.9;
                (
                    self.lane,
                    height * 0.5 - RIDER_HOVER_HEIGHT,
                    Vec3::new(1.18, 2.55, height * 0.5),
                    extension >= 0.10,
                )
            }
            HazardKind::HangingSeed => (
                self.lane + (time * 1.4).sin() * 2.0,
                3.95 + (time * 1.4).cos() * 0.65,
                Vec3::new(1.3, 2.35, 1.07),
                true,
            ),
            HazardKind::PollenBloom => {
                let cycle = (time / 4.0).fract();
                let growth = ((cycle - 0.30) / 0.22).clamp(0.0, 1.0);
                let shrink = ((0.82 - cycle) / 0.16).clamp(0.0, 1.0);
                let radius = 0.9 + 3.20 * growth.min(shrink);
                (
                    self.lane,
                    1.0,
                    Vec3::new(1.68, radius, 1.26),
                    (0.49..0.80).contains(&cycle),
                )
            }
        };
        HazardPose {
            center: Vec3::new(self.distance, lateral, vertical),
            half,
            active,
        }
    }
}

#[derive(Component)]
struct HazardBody(usize);

#[derive(Default)]
struct HazardHistory {
    run_id: u64,
    elapsed: f32,
    racer_offsets: HashMap<Entity, Vec2>,
}

fn spawn_hazards(
    mut commands: Commands,
    track: Res<Track>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    use HazardKind::*;
    let hazards = [
        (0.062, RollingBurr, 0.0, 0.0),
        (0.164, RisingRoot, -4.5, 1.1),
        (0.261, HangingSeed, 3.3, 0.6),
        (0.371, PollenBloom, -3.9, 1.3),
        (0.476, RollingBurr, -1.5, 1.9),
        (0.562, HangingSeed, -3.5, 1.7),
        (0.649, RisingRoot, 4.1, 2.0),
        (0.735, PollenBloom, 3.9, 0.4),
        (0.819, RollingBurr, 1.6, 2.6),
        (0.922, RisingRoot, -3.8, 0.5),
    ]
    .into_iter()
    .map(|(fraction, kind, lane, phase)| Hazard {
        kind,
        distance: track.length * fraction,
        lane,
        phase,
    })
    .collect::<Vec<_>>();

    let bollard = meshes.add(Cuboid::new(0.38, 1.35, 0.38));
    let marker = meshes.add(Cuboid::new(0.8, 0.16, 0.46));
    let socket = meshes.add(Cuboid::new(1.0, 0.09, 1.0));
    let beam = meshes.add(Cuboid::new(1.0, 1.0, 1.0));
    let burr = meshes.add(
        Sphere::new(1.0)
            .mesh()
            .ico(1)
            .unwrap_or_else(|_| Sphere::new(1.0).mesh().uv(12, 8)),
    );
    let thorn = meshes.add(
        Cone {
            radius: 0.22,
            height: 0.8,
        }
        .mesh()
        .resolution(5)
        .build(),
    );
    let loop_mesh = meshes.add(
        Torus::new(0.84, 1.0)
            .mesh()
            .major_resolution(20)
            .minor_resolution(6)
            .build(),
    );
    let shade = materials.add(Color::srgb(0.20, 0.13, 0.09));
    for (index, hazard) in hazards.iter().enumerate() {
        let kind = hazard.kind;
        let color = kind.color();
        let surface = materials.add(StandardMaterial {
            base_color: color,
            emissive: color.to_linear() * 0.24,
            perceptual_roughness: 0.82,
            ..default()
        });
        let tape = materials.add(StandardMaterial {
            base_color: color,
            emissive: color.to_linear() * 0.85,
            ..default()
        });
        let sample = track.sample(hazard.distance);
        // Make local +X agree with TrackSample.right so lane forecasts and
        // local -Z follows track travel. Matches Racer lateral and warning offsets.
        let course = Transform::from_translation(sample.pos).looking_to(sample.tangent, sample.up);
        commands
            .spawn((course, Visibility::default(), Name::new(kind.label())))
            .with_children(|gate| {
                for side in [-1.0, 1.0] {
                    gate.spawn((
                        Mesh3d(bollard.clone()),
                        MeshMaterial3d(shade.clone()),
                        Transform::from_xyz(side * (WIDTH * 0.5 - 0.20), 0.72, 3.5),
                    ));
                    gate.spawn((
                        Mesh3d(marker.clone()),
                        MeshMaterial3d(tape.clone()),
                        Transform::from_xyz(side * (WIDTH * 0.5 - 0.20), 1.31, 3.5),
                    ));
                }
                let footprint = if matches!(kind, RollingBurr) {
                    13.2
                } else {
                    5.5
                };
                gate.spawn((
                    Mesh3d(socket.clone()),
                    MeshMaterial3d(shade.clone()),
                    Transform::from_xyz(hazard.lane, 0.16, 0.0)
                        .with_scale(Vec3::new(footprint, 1.0, 3.0)),
                ));
                gate.spawn((
                    Mesh3d(marker.clone()),
                    MeshMaterial3d(tape.clone()),
                    Transform::from_xyz(hazard.lane, 0.20, 1.6).with_scale(Vec3::new(
                        footprint / 0.8,
                        0.2,
                        0.45,
                    )),
                ));
                // Advance marker gives boost-speed racers time to choose a lane.
                gate.spawn((
                    Mesh3d(marker.clone()),
                    MeshMaterial3d(tape.clone()),
                    Transform::from_xyz(0.0, 0.21, -72.0).with_scale(Vec3::new(
                        WIDTH / 0.8,
                        0.18,
                        0.45,
                    )),
                ));
                if matches!(kind, HangingSeed) {
                    gate.spawn((
                        Mesh3d(beam.clone()),
                        MeshMaterial3d(shade.clone()),
                        Transform::from_xyz(0.0, 8.45, 0.0).with_scale(Vec3::new(WIDTH, 0.28, 0.4)),
                    ));
                    for side in [-1.0, 1.0] {
                        gate.spawn((
                            Mesh3d(beam.clone()),
                            MeshMaterial3d(shade.clone()),
                            Transform::from_xyz(side * (WIDTH * 0.5 - 0.25), 4.2, 0.0)
                                .with_scale(Vec3::new(0.34, 8.4, 0.34)),
                        ));
                    }
                }
                gate.spawn((
                    HazardBody(index),
                    Transform::default(),
                    Visibility::default(),
                ))
                .with_children(|body| {
                    let mesh = match kind {
                        RisingRoot => beam.clone(),
                        PollenBloom => loop_mesh.clone(),
                        RollingBurr | HangingSeed => burr.clone(),
                    };
                    let transform = if matches!(kind, PollenBloom) {
                        Transform::from_rotation(Quat::from_rotation_x(std::f32::consts::FRAC_PI_2))
                    } else {
                        Transform::default()
                    };
                    body.spawn((Mesh3d(mesh), MeshMaterial3d(surface.clone()), transform));
                    if matches!(kind, RollingBurr) {
                        for direction in [
                            Vec3::X,
                            Vec3::NEG_X,
                            Vec3::Y,
                            Vec3::NEG_Y,
                            Vec3::Z,
                            Vec3::NEG_Z,
                        ] {
                            body.spawn((
                                Mesh3d(thorn.clone()),
                                MeshMaterial3d(shade.clone()),
                                Transform::from_translation(direction * 0.91)
                                    .with_rotation(Quat::from_rotation_arc(Vec3::Y, direction)),
                            ));
                        }
                    }
                    if matches!(kind, HangingSeed) {
                        body.spawn((
                            Mesh3d(loop_mesh.clone()),
                            MeshMaterial3d(tape.clone()),
                            Transform::from_scale(Vec3::splat(1.03)),
                        ));
                    }
                });
            });
    }
    commands.insert_resource(ObstacleField {
        length: track.length,
        hazards,
    });
}

#[allow(clippy::too_many_arguments)]
fn step_hazards(
    mut audio: MessageWriter<AudioCue>,
    race: Res<RaceState>,
    frontend: Res<FrontEnd>,
    field: Res<ObstacleField>,
    mut warning: ResMut<HazardWarning>,
    mut history: Local<HazardHistory>,
    mut bodies: Query<(&HazardBody, &mut Transform)>,
    mut racers: Query<(Entity, &mut Racer, &mut RacerStatus, Has<PlayerRacer>)>,
) {
    let elapsed = race.elapsed;
    let new_run = history.run_id != race.run_id;
    if new_run {
        history.run_id = race.run_id;
        history.elapsed = elapsed;
        history.racer_offsets.clear();
        warning.next = None;
    }

    for (body, mut transform) in &mut bodies {
        let hazard = field.hazards[body.0];
        let pose = hazard.pose(elapsed);
        transform.translation = Vec3::new(pose.center.y, pose.center.z + RIDER_HOVER_HEIGHT, 0.0);
        transform.scale = Vec3::new(pose.half.y, pose.half.z, pose.half.x);
        transform.rotation = match hazard.kind {
            HazardKind::RollingBurr => Quat::from_rotation_z((elapsed + hazard.phase) * -3.4),
            _ => Quat::IDENTITY,
        };
        if matches!(hazard.kind, HazardKind::PollenBloom) && !pose.active {
            transform.scale *= 0.45 + 0.15 * (elapsed * TAU).sin();
        }
    }

    if frontend.page != Page::Race || race.finished {
        if frontend.page != Page::Pause {
            warning.next = None;
        }
        return;
    }

    let previous_time = history.elapsed;
    for (entity, mut racer, mut status, player) in &mut racers {
        let current_offset = Vec2::new(racer.lateral, racer.vertical);
        let last_offset = history
            .racer_offsets
            .insert(entity, current_offset)
            .unwrap_or(current_offset);
        let current = Vec3::new(racer.distance, current_offset.x, current_offset.y);
        let previous = Vec3::new(status.previous_distance, last_offset.x, last_offset.y);
        for hazard in &field.hazards {
            if status.hit_recovery > 0.0 {
                break;
            }
            if !crossed_distance(previous.x, current.x, hazard.distance, field.length, 2.7) {
                continue;
            }
            let poses = [hazard.pose(previous_time), hazard.pose(elapsed)];
            if !swept_hit(previous, current, poses, field.length) {
                continue;
            }
            let (loss, slow_seconds, push) = hazard.kind.impact();
            let side = if racer.lateral < poses[1].center.y {
                -1.0
            } else {
                1.0
            };
            let hit = apply_hit(
                &mut racer,
                &mut status,
                loss,
                slow_seconds,
                push * side,
                hazard.kind.hit_notice(),
            );
            if player && hit {
                audio.write(AudioCue::HazardHit);
            }
            break;
        }
        if player {
            warning.next = field.forecast(racer.distance, racer.speed, elapsed, WARNING_RANGE);
        }
    }
    history.elapsed = elapsed;
}

fn swept_hit(previous: Vec3, current: Vec3, poses: [HazardPose; 2], length: f32) -> bool {
    let [start_pose, end_pose] = poses;
    if !start_pose.active && !end_pose.active {
        return false;
    }
    let mut start = previous - start_pose.center;
    let mut end = current - end_pose.center;
    start.x = signed_track_delta(start_pose.center.x, previous.x, length);
    end.x = start.x + (current.x - previous.x);
    if !start_pose.active {
        start = end;
    } else if !end_pose.active {
        end = start;
    }

    // Clip the racer/hazard relative motion against each of the three swept slabs.
    let extent = start_pose.half.max(end_pose.half) + RACER_PADDING;
    let mut enter = 0.0_f32;
    let mut exit = 1.0_f32;
    for axis in 0..3 {
        let delta = end[axis] - start[axis];
        if delta.abs() < 0.0001 {
            if start[axis].abs() > extent[axis] {
                return false;
            }
            continue;
        }
        let a = (-extent[axis] - start[axis]) / delta;
        let b = (extent[axis] - start[axis]) / delta;
        enter = enter.max(a.min(b));
        exit = exit.min(a.max(b));
        if enter > exit {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn burr(distance: f32) -> Hazard {
        Hazard {
            kind: HazardKind::RollingBurr,
            distance,
            lane: 0.0,
            phase: 0.0,
        }
    }

    #[test]
    fn sweep_hits_across_finish_and_preserves_an_escape_lane() {
        let hazard = burr(1.0);
        let pose = hazard.pose(0.0);
        assert!(swept_hit(
            Vec3::new(995.0, 0.0, 1.0),
            Vec3::new(1007.0, 0.0, 1.0),
            [pose; 2],
            1000.0
        ));
        assert!(!swept_hit(
            Vec3::new(995.0, 8.0, 1.0),
            Vec3::new(1007.0, 8.0, 1.0),
            [pose; 2],
            1000.0
        ));
        assert!(!swept_hit(
            Vec3::new(995.0, 0.0, 5.0),
            Vec3::new(1007.0, 0.0, 5.0),
            [pose; 2],
            1000.0
        ));
    }

    #[test]
    fn forecast_predicts_active_phase_after_wrapping() {
        let field = ObstacleField {
            length: 1000.0,
            hazards: vec![Hazard {
                kind: HazardKind::PollenBloom,
                ..burr(20.0)
            }],
        };
        let bloom = field
            .forecast(990.0, 30.0, 1.45, 50.0)
            .expect("pollen in range");
        assert_eq!(bloom.ahead, 30.0);
        assert!(bloom.active);
        assert!(bloom.half_width > 2.0);
        let dormant = field
            .forecast(990.0, 30.0, 0.0, 50.0)
            .expect("pollen in range");
        assert!(!dormant.active);
        assert!(field.forecast(990.0, 30.0, 0.0, 10.0).is_none());
    }

    #[test]
    fn sweep_catches_motion_into_racer_lane() {
        let hazard = burr(10.0);
        let start = hazard.pose(0.0);
        let end = hazard.pose(1.2);
        assert!(swept_hit(
            Vec3::new(7.0, 3.5, 1.0),
            Vec3::new(13.0, 3.5, 1.0),
            [start, end],
            1000.0
        ));
    }

    #[test]
    fn obstacle_hit_respects_guard_and_has_recovery_window() {
        let mut racer = Racer {
            name: "TEST",
            distance: 0.0,
            lateral: 0.0,
            vertical: 0.0,
            speed: 50.0,
            target_lateral: 0.0,
            target_vertical: 0.0,
            max_speed: 76.0,
            phase: 0.0,
            lap: 0,
        };
        let mut status = RacerStatus {
            shield_remaining: 1.0,
            ..default()
        };
        assert!(!apply_hit(
            &mut racer,
            &mut status,
            20.0,
            1.0,
            4.0,
            "burr hit"
        ));
        assert_eq!(racer.speed, 50.0);
        assert_eq!(status.hits_taken, 0);
        assert!(status.hit_recovery > 0.0);

        status.shield_remaining = 0.0;
        status.hit_recovery = 0.0;
        assert!(apply_hit(
            &mut racer,
            &mut status,
            20.0,
            1.0,
            4.0,
            "burr hit"
        ));
        assert!(racer.speed < 50.0);
        assert_eq!(status.hits_taken, 1);
        assert_eq!(status.slow_remaining, 1.0);
        assert_eq!(status.notice, "burr hit");
        assert!(!apply_hit(
            &mut racer,
            &mut status,
            20.0,
            1.0,
            4.0,
            "repeat hit"
        ));
    }
}
