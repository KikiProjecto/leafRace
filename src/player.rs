use bevy::{
    input::gamepad::{Gamepad, GamepadAxis, GamepadButton},
    picking::hover::Hovered,
    prelude::*,
};

use crate::mechanics::{FlightActions, WeaponKind};
use crate::race::{MAX_LATERAL, MAX_VERTICAL, MIN_SPEED, PlayerRacer, Racer, race_dt};
use crate::screens::{FrontEnd, Page, RaceOverlayButton};

const THROTTLE: f32 = 29.0;
const BRAKE: f32 = -38.0;
const DRAG: f32 = 4.0;
const LATERAL_ACCELERATION: f32 = 43.0;
const LIFT_ACCELERATION: f32 = 22.0;

pub fn read_flight_actions(
    keys: Res<ButtonInput<KeyCode>>,
    mouse: Res<ButtonInput<MouseButton>>,
    gamepads: Query<&Gamepad>,
    overlay: Query<(&Hovered, &Visibility), With<RaceOverlayButton>>,
    frontend: Res<FrontEnd>,
    mut actions: ResMut<FlightActions>,
) {
    if frontend.page != Page::Race {
        *actions = FlightActions::default();
        return;
    }

    let gamepad = gamepads.iter().next();
    let stick_x = gamepad
        .and_then(|pad| pad.get(GamepadAxis::LeftStickX))
        .unwrap_or(0.0);
    let stick_y = gamepad
        .and_then(|pad| pad.get(GamepadAxis::LeftStickY))
        .unwrap_or(0.0);
    let trigger = gamepad
        .and_then(|pad| pad.get(GamepadButton::RightTrigger2))
        .unwrap_or(0.0);

    actions.steer = (axis(
        &keys,
        [KeyCode::KeyD, KeyCode::ArrowRight],
        [KeyCode::KeyA, KeyCode::ArrowLeft],
    ) + deadzone(stick_x))
    .clamp(-1.0, 1.0);
    actions.lift = (axis(
        &keys,
        [KeyCode::Space],
        [
            KeyCode::ShiftLeft,
            KeyCode::ShiftRight,
            KeyCode::ControlLeft,
            KeyCode::ControlRight,
        ],
    ) + deadzone(stick_y))
    .clamp(-1.0, 1.0);
    let keyboard_throttle = axis(
        &keys,
        [KeyCode::KeyW, KeyCode::ArrowUp],
        [KeyCode::KeyS, KeyCode::ArrowDown],
    );
    actions.throttle = if keyboard_throttle != 0.0 {
        keyboard_throttle
    } else {
        trigger.clamp(0.0, 1.0)
    };
    actions.boost_pressed =
        keys.pressed(KeyCode::KeyE) || gamepad.is_some_and(|pad| pad.pressed(GamepadButton::South));
    actions.shield_pressed =
        keys.pressed(KeyCode::KeyQ) || gamepad.is_some_and(|pad| pad.pressed(GamepadButton::East));
    actions.fire_pressed = keys.just_pressed(KeyCode::KeyF)
        || (mouse.just_pressed(MouseButton::Left)
            && !overlay
                .iter()
                .any(|(hovered, visibility)| hovered.get() && *visibility == Visibility::Visible))
        || gamepad.is_some_and(|pad| pad.just_pressed(GamepadButton::West));
    actions.next_weapon_pressed = keys.just_pressed(KeyCode::Tab)
        || gamepad.is_some_and(|pad| pad.just_pressed(GamepadButton::North));
    actions.selected_weapon = if keys.just_pressed(KeyCode::Digit1)
        || gamepad.is_some_and(|pad| pad.just_pressed(GamepadButton::DPadLeft))
    {
        Some(WeaponKind::AcornBolt)
    } else if keys.just_pressed(KeyCode::Digit2)
        || gamepad.is_some_and(|pad| pad.just_pressed(GamepadButton::DPadUp))
    {
        Some(WeaponKind::ThornMine)
    } else if keys.just_pressed(KeyCode::Digit3)
        || gamepad.is_some_and(|pad| pad.just_pressed(GamepadButton::DPadRight))
    {
        Some(WeaponKind::PollenPulse)
    } else {
        None
    };
    actions.recenter_pressed = keys.just_pressed(KeyCode::KeyR)
        || gamepad.is_some_and(|pad| pad.just_pressed(GamepadButton::LeftThumb));
}

pub fn player_controls(
    time: Res<Time>,
    actions: Res<FlightActions>,
    mut query: Query<&mut Racer, With<PlayerRacer>>,
) {
    let Ok(mut racer) = query.single_mut() else {
        return;
    };
    let dt = race_dt(&time);
    racer.target_lateral = (racer.target_lateral + actions.steer * LATERAL_ACCELERATION * dt)
        .clamp(-MAX_LATERAL, MAX_LATERAL);
    if actions.lift.abs() > 0.01 {
        racer.target_vertical = (racer.target_vertical + actions.lift * LIFT_ACCELERATION * dt)
            .clamp(0.0, MAX_VERTICAL);
    } else {
        racer.target_vertical *= (-2.4 * dt).exp();
    }
    let acceleration = if actions.throttle > 0.02 {
        THROTTLE * actions.throttle
    } else if actions.throttle < -0.02 {
        BRAKE * -actions.throttle
    } else {
        DRAG
    };
    racer.speed = (racer.speed + acceleration * dt).clamp(MIN_SPEED, racer.max_speed + 18.0);
    if actions.recenter_pressed {
        racer.target_lateral = (racer.lateral / 5.0).round() * 5.0;
        racer.target_vertical = 0.0;
    }
}

pub fn axis<const N: usize, const M: usize>(
    keys: &ButtonInput<KeyCode>,
    positive: [KeyCode; N],
    negative: [KeyCode; M],
) -> f32 {
    let pos = positive.iter().any(|k| keys.pressed(*k));
    let neg = negative.iter().any(|k| keys.pressed(*k));
    (pos as i8 - neg as i8) as f32
}

fn deadzone(value: f32) -> f32 {
    let value = value.clamp(-1.0, 1.0);
    if value.abs() <= 0.16 {
        0.0
    } else {
        value.signum() * ((value.abs() - 0.16) / 0.84).clamp(0.0, 1.0)
    }
}
