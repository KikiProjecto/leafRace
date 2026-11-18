use bevy::{
    input::mouse::{MouseMotion, MouseScrollPixelsPerLine, MouseScrollUnit, MouseWheel},
    prelude::*,
};

use crate::race::{PlayerRacer, RaceStep, Racer};
use crate::screens::{FrontEnd, Page};
use crate::track::Track;

#[derive(Component)]
pub struct ChaseCamera;

#[derive(Component, Default)]
pub struct CameraRig {
    mode: RaceCameraMode,
    in_race: bool,
}

type ChaseCameraQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static mut Transform,
        &'static mut CameraRig,
        &'static mut Projection,
    ),
    (With<ChaseCamera>, Without<PlayerRacer>),
>;

impl CameraRig {
    pub fn mode(&self) -> RaceCameraMode {
        self.mode
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RaceCameraMode {
    #[default]
    ThirdPersonBack,
    FirstPerson,
    ThirdPersonFront,
}

impl RaceCameraMode {
    fn next(self) -> Self {
        match self {
            Self::ThirdPersonBack => Self::FirstPerson,
            Self::FirstPerson => Self::ThirdPersonFront,
            Self::ThirdPersonFront => Self::ThirdPersonBack,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ThirdPersonBack => "Third person back",
            Self::FirstPerson => "First person",
            Self::ThirdPersonFront => "Third person front",
        }
    }
}

pub struct ChaseCameraPlugin;

#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CameraStep;

impl Plugin for ChaseCameraPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Startup, spawn_camera)
            .configure_sets(Update, CameraStep.after(RaceStep))
            .add_systems(Update, follow_player.in_set(CameraStep));
    }
}

fn spawn_camera(mut commands: Commands, track: Res<Track>, sky: Res<ClearColor>) {
    let start = track.samples[0];
    let pos = start.pos + start.up * 4.0 - start.tangent * 13.0;
    commands.spawn((
        Camera3d::default(),
        Projection::Perspective(PerspectiveProjection {
            fov: 75f32.to_radians(),
            ..default()
        }),
        DistanceFog {
            color: sky.0,
            falloff: FogFalloff::Linear {
                start: 120.0,
                end: 650.0,
            },
            ..default()
        },
        Transform::from_translation(pos).looking_at(start.pos + start.tangent * 10.0, Vec3::Y),
        ChaseCamera,
        CameraRig::default(),
    ));
}

#[allow(clippy::too_many_arguments)]
fn follow_player(
    time: Res<Time>,
    track: Res<Track>,
    player: Query<(&Racer, &Transform), With<PlayerRacer>>,
    keys: Res<ButtonInput<KeyCode>>,
    mouse_buttons: Res<ButtonInput<MouseButton>>,
    mut mouse_motion: MessageReader<MouseMotion>,
    mut mouse_wheel: MessageReader<MouseWheel>,
    pixels_per_line: Res<MouseScrollPixelsPerLine>,
    mut frontend: ResMut<FrontEnd>,
    mut camera: ChaseCameraQuery,
) {
    let mouse_delta = mouse_motion
        .read()
        .fold(Vec2::ZERO, |sum, motion| sum + motion.delta);
    let scroll_delta = mouse_wheel
        .read()
        .map(|wheel| normalized_scroll(wheel.unit, wheel.y, &pixels_per_line))
        .sum::<f32>();
    if frontend.page == Page::Pause {
        return;
    }
    let Ok((racer, rider)) = player.single() else {
        return;
    };
    let Ok((mut camera, mut rig, mut projection)) = camera.single_mut() else {
        return;
    };

    let s = track.sample(racer.distance);
    let anchor = rider.translation;
    let dt = time.delta_secs().min(0.05);
    let in_race = frontend.page == Page::Race;
    let page_changed = in_race != rig.in_race;
    rig.in_race = in_race;

    if in_race {
        let mode_changed = keys.just_pressed(KeyCode::KeyC);
        if mode_changed {
            rig.mode = rig.mode.next();
        }
        if keys.just_pressed(KeyCode::KeyV) {
            frontend.camera_assist = !frontend.camera_assist;
        }
        let zoom_direction =
            (keys.pressed(KeyCode::Equal) as i8 - keys.pressed(KeyCode::Minus) as i8) as f32;
        frontend.camera_zoom = (frontend.camera_zoom + zoom_direction * dt * 0.65).clamp(0.65, 1.5);

        let zoom = frontend.camera_zoom;
        let center = anchor + s.up * 1.25;
        let (desired, focus) = match rig.mode() {
            RaceCameraMode::ThirdPersonBack => (
                anchor + s.up * 4.5 - s.tangent * (12.0 * zoom),
                center + s.tangent * 8.0,
            ),
            RaceCameraMode::FirstPerson => {
                // Seat the eye point ahead of the rider's face even while the leaf banks.
                let eye = rider.transform_point(Vec3::new(0.0, 1.58, -0.85));
                (eye, eye + s.tangent * 32.0)
            }
            RaceCameraMode::ThirdPersonFront => {
                (anchor + s.up * 3.3 + s.tangent * (13.0 * zoom), center)
            }
        };
        let first_person = rig.mode() == RaceCameraMode::FirstPerson;
        if let Projection::Perspective(perspective) = projection.as_mut() {
            perspective.fov = if first_person {
                (75.0 * zoom.sqrt()).to_radians()
            } else {
                75_f32.to_radians()
            };
        }

        if page_changed || mode_changed || camera.translation.distance_squared(desired) > 1600.0 {
            *camera = Transform::from_translation(desired).looking_at(focus, Vec3::Y);
        } else {
            aim_smooth(
                &mut camera,
                desired,
                focus,
                dt,
                frontend.camera_assist,
                first_person,
            );
        }
    } else {
        // Lobby/store preview orbit accumulates per frame to avoid jumps when
        // auto orbit is toggled. RMB drag adds direct mouse orbit control.
        if matches!(frontend.page, Page::Lobby | Page::Store) {
            if frontend.lobby_auto_orbit {
                frontend.camera_orbit += dt * 0.10;
            }
            if mouse_buttons.pressed(MouseButton::Right) {
                frontend.camera_orbit -= mouse_delta.x * 0.006;
            }
            frontend.camera_zoom = (frontend.camera_zoom - scroll_delta * 0.06).clamp(0.65, 1.5);
        }
        let angle = frontend.camera_orbit;
        let radius = 17.0 * frontend.camera_zoom;
        let radial = -s.tangent * angle.cos() + s.right * angle.sin();
        let desired = anchor + radial * radius + s.up * (5.0 * frontend.camera_zoom);
        let focus = anchor + s.up * 1.7;
        if page_changed {
            if let Projection::Perspective(perspective) = projection.as_mut() {
                perspective.fov = 75_f32.to_radians();
            }
            *camera = Transform::from_translation(desired).looking_at(focus, Vec3::Y);
        } else {
            aim_smooth(&mut camera, desired, focus, dt, true, false);
        }
    }
}

fn normalized_scroll(
    unit: MouseScrollUnit,
    delta: f32,
    pixels_per_line: &MouseScrollPixelsPerLine,
) -> f32 {
    match unit {
        MouseScrollUnit::Line => delta,
        MouseScrollUnit::Pixel => delta / *pixels_per_line,
    }
}

fn aim_smooth(
    camera: &mut Transform,
    desired: Vec3,
    focus: Vec3,
    dt: f32,
    assisted: bool,
    fixed_mount: bool,
) {
    let position_rate = if assisted { 22.0 } else { 34.0 };
    let rotation_rate = if assisted { 12.0 } else { 22.0 };
    let position_alpha = 1.0 - (-position_rate * dt).exp();
    let rotation_alpha = 1.0 - (-rotation_rate * dt).exp();

    camera.translation = if fixed_mount {
        desired
    } else {
        camera.translation.lerp(desired, position_alpha)
    };
    let mut target = Transform::from_translation(camera.translation);
    target.look_at(focus, Vec3::Y);
    camera.rotation = camera.rotation.slerp(target.rotation, rotation_alpha);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn race_modes_cycle_back_first_person_front() {
        let back = RaceCameraMode::default();
        assert_eq!(back, RaceCameraMode::ThirdPersonBack);
        assert_eq!(back.next(), RaceCameraMode::FirstPerson);
        assert_eq!(back.next().next(), RaceCameraMode::ThirdPersonFront);
        assert_eq!(back.next().next().next(), back);
    }

    #[test]
    fn first_person_mount_has_no_position_lag() {
        let mut camera = Transform::from_xyz(0.0, 1.58, 0.0);
        let eye = Vec3::new(0.0, 1.58, -8.0);
        aim_smooth(
            &mut camera,
            eye,
            eye - Vec3::Z * 32.0,
            1.0 / 60.0,
            true,
            true,
        );
        assert_eq!(camera.translation, eye);
    }

    #[test]
    fn scroll_delta_normalizes_pixels_to_lines() {
        let pixels_per_line = MouseScrollPixelsPerLine::default();
        assert_eq!(
            normalized_scroll(MouseScrollUnit::Pixel, 100.0, &pixels_per_line),
            1.0
        );
        assert_eq!(
            normalized_scroll(MouseScrollUnit::Line, 2.0, &pixels_per_line),
            2.0
        );
    }
}
