use bevy::ecs::{query::QueryData, system::SystemParam};
use bevy::input::{
    gamepad::{Gamepad, GamepadButton},
    keyboard::Key,
};
use bevy::picking::hover::Hovered;
use bevy::prelude::*;
use bevy::ui::Pressed;
use bevy::ui_widgets::{Activate, Button};
use zeroize::{Zeroize, Zeroizing};

use crate::audio::{AudioCue, AudioSettings};
use crate::models::{PlayerLeaf, PlayerRiderStyle};
use crate::online::{OnlineClient, OnlineRequest, OnlineStatus};
use crate::progression::{
    CareerProgress, RaceOptions, StoreError, buy_leaf, buy_rider, set_lap_option,
};
use crate::race::{PlayerRacer, RaceState, Racer, START_SPEED};
use crate::track::{Track, TrackSample};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    Lobby,
    Store,
    Controls,
    Settings,
    Online,
    Race,
    Pause,
}

#[derive(Resource)]
pub struct FrontEnd {
    pub page: Page,
    pub cursor: usize,
    pub show_race_hud: bool,
    pub camera_orbit: f32,
    pub camera_zoom: f32,
    pub camera_assist: bool,
    pub lobby_auto_orbit: bool,
    pub store_message: String,
    pub online_username: String,
    pub online_password: Zeroizing<String>,
    pub online_room_name: String,
    pub online_room_code: String,
    pub online_chat: String,
    pub online_message: String,
    pub online_signup: bool,
    pub online_public: bool,
}

impl Default for FrontEnd {
    fn default() -> Self {
        Self {
            page: Page::Lobby,
            cursor: 0,
            show_race_hud: true,
            camera_orbit: 0.0,
            camera_zoom: 1.0,
            camera_assist: true,
            lobby_auto_orbit: true,
            store_message: String::new(),
            online_username: String::new(),
            online_password: Zeroizing::new(String::new()),
            online_room_name: "Forest Sprint".into(),
            online_room_code: String::new(),
            online_chat: String::new(),
            online_message: "Sign in or create an account to play online.".into(),
            online_signup: true,
            online_public: true,
        }
    }
}

#[derive(Component)]
pub struct MenuText;

#[derive(Component)]
pub struct MenuBackdrop;

#[derive(Component, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RaceOverlayButton {
    Pause,
    Hud,
}

impl RaceOverlayButton {
    fn label(self, frontend: &FrontEnd) -> &'static str {
        match self {
            Self::Pause if frontend.page == Page::Pause => "Resume",
            Self::Pause => "Pause",
            Self::Hud if frontend.show_race_hud => "Hide HUD",
            Self::Hud => "Show HUD",
        }
    }
}

pub struct ScreensPlugin;

const LEAF_NAMES: [&str; 4] = ["SPROUT", "SUNBLOOM", "MOSS", "CLOVER"];
const RIDER_NAMES: [&str; 4] = ["SCOUT", "CLOUDHOPPER", "FIRETAIL", "BREEZE"];

#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MenuInput;

impl Plugin for ScreensPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<FrontEnd>()
            .add_systems(Startup, spawn_frontend)
            .add_systems(
                Update,
                (
                    handle_frontend_input.in_set(MenuInput),
                    (render_frontend, update_race_overlay).after(crate::camera::CameraStep),
                ),
            );
    }
}

fn spawn_frontend(mut commands: Commands) {
    commands.spawn((
        MenuBackdrop,
        Node {
            position_type: PositionType::Absolute,
            left: px(26),
            top: px(26),
            width: px(450),
            height: percent(90),
            padding: UiRect::axes(px(28), px(24)),
            flex_direction: FlexDirection::Column,
            row_gap: px(12),
            border_radius: BorderRadius::all(px(12)),
            ..default()
        },
        BackgroundColor(Color::srgba(0.025, 0.08, 0.09, 0.88)),
        BorderColor::all(Color::srgba(0.48, 0.91, 0.60, 0.75)),
        children![(
            MenuText,
            Text::new(""),
            TextFont {
                font_size: FontSize::Px(21.0),
                ..default()
            },
            TextColor(Color::srgb(0.91, 0.97, 0.87)),
            TextLayout::default(),
            Node {
                flex_grow: 1.0,
                ..default()
            },
        )],
    ));

    for (button, top, label) in [
        (RaceOverlayButton::Pause, 18, "Pause"),
        (RaceOverlayButton::Hud, 64, "Hide HUD"),
    ] {
        commands
            .spawn((
                Button,
                button,
                Hovered::default(),
                Visibility::Hidden,
                GlobalZIndex(10),
                Node {
                    position_type: PositionType::Absolute,
                    right: px(18),
                    top: px(top),
                    width: px(108),
                    height: px(40),
                    justify_content: JustifyContent::Center,
                    align_items: AlignItems::Center,
                    border: UiRect::all(px(1)),
                    border_radius: BorderRadius::all(px(8)),
                    ..default()
                },
                BackgroundColor(Color::srgba(0.025, 0.08, 0.09, 0.84)),
                BorderColor::all(Color::srgba(0.48, 0.91, 0.60, 0.70)),
                children![(
                    Pickable::IGNORE,
                    Text::new(label),
                    TextFont {
                        font_size: FontSize::Px(17.0),
                        ..default()
                    },
                    TextColor(Color::srgb(0.91, 0.97, 0.87)),
                )],
            ))
            .observe(activate_race_overlay);
    }
}

fn activate_race_overlay(
    activate: On<Activate>,
    buttons: Query<&RaceOverlayButton>,
    mut frontend: ResMut<FrontEnd>,
    mut audio: MessageWriter<AudioCue>,
) {
    match (buttons.get(activate.entity), frontend.page) {
        (Ok(RaceOverlayButton::Pause), Page::Race) => {
            frontend.page = Page::Pause;
            frontend.cursor = 0;
        }
        (Ok(RaceOverlayButton::Pause), Page::Pause) => {
            frontend.page = Page::Race;
            frontend.cursor = 0;
        }
        (Ok(RaceOverlayButton::Hud), Page::Race) => {
            frontend.show_race_hud = !frontend.show_race_hud;
        }
        _ => return,
    }
    audio.write(AudioCue::MenuConfirm);
}

#[derive(QueryData)]
#[query_data(mutable)]
struct OverlayButtonData {
    kind: &'static RaceOverlayButton,
    children: &'static Children,
    hovered: &'static Hovered,
    pressed: Has<Pressed>,
    visibility: &'static mut Visibility,
    background: &'static mut BackgroundColor,
}

fn update_race_overlay(
    frontend: Res<FrontEnd>,
    mut buttons: Query<OverlayButtonData>,
    mut labels: Query<&mut Text>,
) {
    for mut button in &mut buttons {
        let visible = frontend.page == Page::Race
            || (*button.kind == RaceOverlayButton::Pause && frontend.page == Page::Pause);
        button.visibility.set_if_neq(if visible {
            Visibility::Visible
        } else {
            Visibility::Hidden
        });
        if !visible {
            continue;
        }
        let color = if button.pressed {
            Color::srgba(0.11, 0.34, 0.22, 0.96)
        } else if button.hovered.get() {
            Color::srgba(0.07, 0.23, 0.17, 0.94)
        } else {
            Color::srgba(0.025, 0.08, 0.09, 0.84)
        };
        button.background.set_if_neq(BackgroundColor(color));
        let label = button.kind.label(&frontend);
        for child in button.children {
            if let Ok(mut text) = labels.get_mut(*child)
                && **text != label
            {
                label.clone_into(&mut text.0);
            }
        }
    }
}

#[derive(SystemParam)]
struct FrontEndInput<'w, 's> {
    audio: MessageWriter<'w, AudioCue>,
    keys: Res<'w, ButtonInput<KeyCode>>,
    typed_keys: Res<'w, ButtonInput<Key>>,
    gamepads: Query<'w, 's, &'static Gamepad>,
    time: Res<'w, Time>,
    frontend: ResMut<'w, FrontEnd>,
    progress: ResMut<'w, CareerProgress>,
    race_options: ResMut<'w, RaceOptions>,
    audio_settings: ResMut<'w, AudioSettings>,
    online: Option<ResMut<'w, OnlineClient>>,
    online_race: ResMut<'w, crate::online_race::OnlineRaceState>,
    track: Res<'w, Track>,
    racer: Query<'w, 's, (&'static mut Racer, &'static mut Transform), With<PlayerRacer>>,
    rivals: Query<'w, 's, (&'static mut Racer, &'static mut Transform), Without<PlayerRacer>>,
    race_state: ResMut<'w, RaceState>,
    leaf_material: Query<'w, 's, &'static MeshMaterial3d<StandardMaterial>, With<PlayerLeaf>>,
    vein_material: Query<
        'w,
        's,
        &'static MeshMaterial3d<StandardMaterial>,
        With<crate::models::PlayerLeafVeins>,
    >,
    rider_materials:
        Query<'w, 's, &'static MeshMaterial3d<StandardMaterial>, With<PlayerRiderStyle>>,
    materials: ResMut<'w, Assets<StandardMaterial>>,
}

fn handle_frontend_input(input: FrontEndInput) {
    let FrontEndInput {
        mut audio,
        keys,
        typed_keys,
        gamepads,
        time,
        mut frontend,
        mut progress,
        mut race_options,
        mut audio_settings,
        mut online,
        mut online_race,
        track,
        mut racer,
        mut rivals,
        mut race_state,
        leaf_material,
        vein_material,
        rider_materials,
        mut materials,
    } = input;
    let pad = gamepads.iter().next();
    let menu_down = keys.just_pressed(KeyCode::ArrowDown)
        || keys.just_pressed(KeyCode::KeyS)
        || pad.is_some_and(|gamepad| gamepad.just_pressed(GamepadButton::DPadDown));
    let menu_up = keys.just_pressed(KeyCode::ArrowUp)
        || keys.just_pressed(KeyCode::KeyW)
        || pad.is_some_and(|gamepad| gamepad.just_pressed(GamepadButton::DPadUp));
    let menu_confirm = keys.just_pressed(KeyCode::Enter)
        || keys.just_pressed(KeyCode::Space)
        || pad.is_some_and(|gamepad| gamepad.just_pressed(GamepadButton::South));
    if frontend.page == Page::Race {
        if keys.just_pressed(KeyCode::Escape) {
            frontend.page = Page::Pause;
            frontend.cursor = 0;
        }
        return;
    }

    let entries = match frontend.page {
        Page::Lobby => 7,
        Page::Pause => 3,
        Page::Store => 8,
        Page::Controls => 1,
        Page::Settings => 5,
        Page::Online => 15,
        Page::Race => 0,
    };
    if menu_down {
        frontend.cursor = (frontend.cursor + 1) % entries.max(1);
    }
    if menu_up {
        frontend.cursor = frontend
            .cursor
            .checked_sub(1)
            .unwrap_or(entries.saturating_sub(1));
    }
    if menu_down || menu_up {
        audio.write(AudioCue::MenuMove);
    }

    if frontend.page == Page::Settings {
        if keys.just_pressed(KeyCode::KeyM) {
            audio_settings.toggle_mute();
            audio.write(AudioCue::MenuConfirm);
        }
        let direction = if keys.just_pressed(KeyCode::ArrowRight) {
            0.05
        } else if keys.just_pressed(KeyCode::ArrowLeft) {
            -0.05
        } else {
            0.0
        };
        if direction != 0.0 {
            match frontend.cursor {
                1 => {
                    let volume = audio_settings.music + direction;
                    audio_settings.set_music(volume);
                }
                2 => {
                    let volume = audio_settings.sfx + direction;
                    audio_settings.set_sfx(volume);
                }
                3 => {
                    let volume = audio_settings.master + direction;
                    audio_settings.set_master(volume);
                }
                _ => {}
            }
        }
    }

    if frontend.page == Page::Store || (frontend.page == Page::Lobby && frontend.cursor != 5) {
        let direction = if keys.pressed(KeyCode::KeyE) || keys.pressed(KeyCode::ArrowRight) {
            1.0
        } else if keys.pressed(KeyCode::KeyQ) || keys.pressed(KeyCode::ArrowLeft) {
            -1.0
        } else {
            0.0
        };
        frontend.camera_orbit += direction * time.delta_secs() * 1.4;
        frontend.camera_zoom = (frontend.camera_zoom
            + (keys.pressed(KeyCode::Equal) as i8 - keys.pressed(KeyCode::Minus) as i8) as f32
                * time.delta_secs())
        .clamp(0.65, 1.5);
    }

    if frontend.page == Page::Lobby && frontend.cursor == 5 {
        let direction =
            if keys.just_pressed(KeyCode::ArrowRight) || keys.just_pressed(KeyCode::KeyE) {
                1_i8
            } else if keys.just_pressed(KeyCode::ArrowLeft) || keys.just_pressed(KeyCode::KeyQ) {
                -1_i8
            } else {
                0
            };
        if direction != 0 {
            let choices = [1_u8, 3, 5];
            let current = choices
                .iter()
                .position(|laps| *laps == race_options.laps)
                .unwrap_or(1);
            let next = (current as i8 + direction).rem_euclid(choices.len() as i8) as usize;
            let _ = set_lap_option(&mut race_options, choices[next]);
        }
    }

    if keys.just_pressed(KeyCode::Escape) {
        if frontend.page == Page::Online {
            frontend.online_password.zeroize();
        }
        frontend.page = match frontend.page {
            Page::Pause => Page::Race,
            Page::Lobby => Page::Lobby,
            _ => Page::Lobby,
        };
        frontend.cursor = 0;
    }

    if frontend.page == Page::Online {
        handle_online_text(&typed_keys, &mut frontend);
        if frontend.online_room_code.is_empty()
            && let Some(room) = online_race.rooms.first()
        {
            frontend.online_room_code = room.code.clone();
        }
    }

    if !menu_confirm {
        return;
    }
    audio.write(AudioCue::MenuConfirm);

    let previous_page = frontend.page;
    match frontend.page {
        Page::Lobby => match frontend.cursor {
            0 => {
                reset_race(&track, &mut racer, &mut rivals, &mut race_state);
                frontend.page = Page::Race;
            }
            1 => frontend.page = Page::Store,
            2 => frontend.page = Page::Controls,
            3 => frontend.page = Page::Settings,
            4 => frontend.lobby_auto_orbit = !frontend.lobby_auto_orbit,
            5 => {
                let choices = [1_u8, 3, 5];
                let current = choices
                    .iter()
                    .position(|laps| *laps == race_options.laps)
                    .unwrap_or(1);
                let _ = set_lap_option(&mut race_options, choices[(current + 1) % choices.len()]);
            }
            6 => frontend.page = Page::Online,
            _ => {}
        },
        Page::Store => {
            let index = frontend.cursor;
            let purchase = if index < 4 {
                buy_leaf(&mut progress, index)
            } else {
                buy_rider(&mut progress, index - 4)
            };
            match purchase {
                Ok(()) if index < 4 => {
                    frontend.store_message = format!("{} leaf equipped!", LEAF_NAMES[index]);
                    if let Ok(material) = leaf_material.single()
                        && let Some(mut material) = materials.get_mut(&material.0)
                    {
                        material.base_color = leaf_color(index);
                    }
                    if let Ok(material) = vein_material.single()
                        && let Some(mut material) = materials.get_mut(&material.0)
                    {
                        material.base_color = vein_color(index);
                    }
                }
                Ok(()) => {
                    let rider = index - 4;
                    frontend.store_message = format!("{} outfit equipped!", RIDER_NAMES[rider]);
                    for material in &rider_materials {
                        if let Some(mut material) = materials.get_mut(&material.0) {
                            material.base_color = rider_color(rider);
                        }
                    }
                }
                Err(StoreError::InsufficientCoins { needed }) => {
                    frontend.store_message = format!("Not enough coins. Need {needed} more.");
                }
                Err(_) => frontend.store_message = "That item is unavailable.".into(),
            }
        }
        Page::Controls => frontend.page = Page::Lobby,
        Page::Settings => match frontend.cursor {
            0 => frontend.camera_assist = !frontend.camera_assist,
            4 => audio_settings.toggle_mute(),
            _ => {}
        },
        Page::Online => handle_online_action(&mut frontend, &race_options, online.as_deref_mut()),
        Page::Pause => match frontend.cursor {
            0 => frontend.page = Page::Race,
            1 => {
                stop_online_match(online.as_deref_mut(), &mut online_race);
                reset_race(&track, &mut racer, &mut rivals, &mut race_state);
                frontend.page = Page::Race;
            }
            _ => {
                stop_online_match(online.as_deref_mut(), &mut online_race);
                reset_race(&track, &mut racer, &mut rivals, &mut race_state);
                frontend.page = Page::Lobby;
            }
        },
        Page::Race => {}
    }
    if frontend.page != previous_page {
        frontend.cursor = 0;
    }
}

fn handle_online_text(keys: &ButtonInput<Key>, frontend: &mut FrontEnd) {
    let cursor = frontend.cursor;
    if cursor == 2 {
        if keys.just_pressed(Key::Tab) {
            frontend.online_signup = !frontend.online_signup;
        }
        return;
    }
    if cursor == 5 {
        if keys.just_pressed(Key::Tab) {
            frontend.online_public = !frontend.online_public;
        }
        return;
    }
    let target = match cursor {
        0 => Some(&mut frontend.online_username),
        1 => Some(&mut *frontend.online_password),
        4 => Some(&mut frontend.online_room_name),
        7 => Some(&mut frontend.online_room_code),
        10 => Some(&mut frontend.online_chat),
        _ => None,
    };
    let Some(target) = target else { return };
    for key in keys.get_just_pressed() {
        match key {
            Key::Character(text) => {
                for character in text.chars().filter(|character| match cursor {
                    0 => character.is_ascii_alphanumeric() || matches!(character, '_' | '-'),
                    7 => character.is_ascii_alphanumeric(),
                    4 | 10 => character.is_ascii_graphic() || *character == ' ',
                    _ => character.is_ascii_graphic(),
                }) {
                    if target.len() < 128 {
                        target.push(character);
                    }
                }
            }
            Key::Backspace => {
                target.pop();
            }
            _ => {}
        }
    }
}

fn handle_online_action(
    frontend: &mut FrontEnd,
    options: &RaceOptions,
    client: Option<&mut OnlineClient>,
) {
    let Some(client) = client else {
        frontend.online_message = "Online service is not initialized.".into();
        return;
    };
    let request = match frontend.cursor {
        2 => {
            frontend.online_signup = !frontend.online_signup;
            return;
        }
        3 => {
            if client.view().status != OnlineStatus::Offline {
                OnlineRequest::Logout
            } else {
                let username = frontend.online_username.trim().to_owned();
                let password = std::mem::take(&mut *frontend.online_password);
                if frontend.online_signup {
                    OnlineRequest::SignUp { username, password }
                } else {
                    OnlineRequest::Login { username, password }
                }
            }
        }
        5 => {
            frontend.online_public = !frontend.online_public;
            return;
        }
        6 => OnlineRequest::CreateRoom {
            name: frontend.online_room_name.trim().to_owned(),
            public: frontend.online_public,
            laps: options.laps,
        },
        8 => OnlineRequest::JoinRoom {
            code: frontend.online_room_code.trim().to_owned(),
        },
        9 => OnlineRequest::ListRooms,
        11 => OnlineRequest::Chat {
            text: std::mem::take(&mut frontend.online_chat),
        },
        12 => OnlineRequest::StartRoom,
        13 => OnlineRequest::LeaveRoom,
        14 => {
            frontend.online_password.zeroize();
            frontend.page = Page::Lobby;
            frontend.cursor = 0;
            return;
        }
        _ => return,
    };
    frontend.online_message = match client.request(request) {
        Ok(()) => "Request sent.".into(),
        Err(message) => message.into(),
    };
}

fn stop_online_match(
    client: Option<&mut OnlineClient>,
    online_race: &mut crate::online_race::OnlineRaceState,
) {
    online_race.room_started = false;
    online_race.started_room = None;
    online_race.active_room = None;
    if let Some(client) = client
        && client.view().status == OnlineStatus::InRoom
    {
        let _ = client.request(OnlineRequest::LeaveRoom);
    }
}

#[allow(clippy::too_many_arguments)]
fn render_frontend(
    frontend: Res<FrontEnd>,
    progress: Res<CareerProgress>,
    race_options: Res<RaceOptions>,
    audio_settings: Res<AudioSettings>,
    online: Option<Res<OnlineClient>>,
    online_race: Option<Res<crate::online_race::OnlineRaceState>>,
    mut panel: Query<&mut Visibility, With<MenuBackdrop>>,
    mut text: Query<&mut Text, With<MenuText>>,
) {
    if let Ok(mut visibility) = panel.single_mut() {
        *visibility = if frontend.page == Page::Race {
            Visibility::Hidden
        } else {
            Visibility::Visible
        };
    }
    let Ok(mut text) = text.single_mut() else {
        return;
    };
    let (title, lines): (String, Vec<String>) = match frontend.page {
        Page::Lobby => (
            "LEAF RACE  /  SKY CIRCUIT".into(),
            vec![
                "A tiny racer. A very big sky.".into(),
                String::new(),
                "Choose a destination".into(),
                "START RACE".into(),
                "LEAF STORE".into(),
                "FLIGHT SCHOOL".into(),
                "SETTINGS".into(),
                if frontend.lobby_auto_orbit {
                    "AUTO ORBIT: ON".into()
                } else {
                    "AUTO ORBIT: OFF".into()
                },
                format!("RACE LENGTH: {} LAPS  (LEFT / RIGHT)", race_options.laps),
                "ONLINE PLAY".into(),
                String::new(),
                "Q / E   rotate view".into(),
                "- / +   camera distance".into(),
                "ENTER   select     ↑ ↓   browse".into(),
                String::new(),
                "Right-drag orbit    scroll zoom".into(),
            ],
        ),
        Page::Store => (
            "LEAF STORE".into(),
            vec![
                "Leaf colors and rider outfits".into(),
                format!("Coins: {}", progress.coins),
                format!("Race points: {}", progress.points),
                frontend.store_message.clone(),
                store_option(
                    progress.equipped_leaf,
                    &progress.unlocked_leaves,
                    0,
                    "SPROUT",
                    0,
                ),
                store_option(
                    progress.equipped_leaf,
                    &progress.unlocked_leaves,
                    1,
                    "SUNBLOOM",
                    450,
                ),
                store_option(
                    progress.equipped_leaf,
                    &progress.unlocked_leaves,
                    2,
                    "MOSS",
                    700,
                ),
                store_option(
                    progress.equipped_leaf,
                    &progress.unlocked_leaves,
                    3,
                    "CLOVER",
                    950,
                ),
                "RIDER OUTFITS".into(),
                store_option(
                    progress.equipped_rider + 4,
                    &progress.unlocked_riders,
                    4,
                    "SCOUT",
                    0,
                ),
                store_option(
                    progress.equipped_rider + 4,
                    &progress.unlocked_riders,
                    5,
                    "CLOUDHOPPER",
                    450,
                ),
                store_option(
                    progress.equipped_rider + 4,
                    &progress.unlocked_riders,
                    6,
                    "FIRETAIL",
                    700,
                ),
                store_option(
                    progress.equipped_rider + 4,
                    &progress.unlocked_riders,
                    7,
                    "BREEZE",
                    950,
                ),
                "↑ ↓ browse, ENTER buy / equip".into(),
                "ESC return to lobby".into(),
            ],
        ),
        Page::Controls => (
            "FLIGHT SCHOOL".into(),
            [
                "W / ↑       accelerate",
                "S / ↓       brake",
                "A D / ← →   steer across the leaf",
                "SPACE       gain altitude",
                "SHIFT       dive for speed",
                "C           cycle camera view",
                "V           toggle camera smoothing",
                "Lobby/store: Q / E or right-drag rotate preview",
                "Lobby/store: wheel or - / + zoom preview",
                "Race: E boost   Q guard   F fire   Tab cycle weapon",
                "Race: 1-3 select weapon   R recenter your line",
                "Cross the glowing checkpoints to earn coins",
                "ESC         pause / resume",
                "",
                "Follow the bend and draft rivals.",
                "Keep your line smooth through turns.",
                "ENTER or ESC to return",
            ]
            .map(str::to_owned)
            .to_vec(),
        ),
        Page::Settings => (
            "SETTINGS".into(),
            vec![
                format!(
                    "Camera assist: {}",
                    if frontend.camera_assist { "ON" } else { "OFF" }
                ),
                format!(
                    "Music volume: {:02}%",
                    (audio_settings.music * 100.0).round()
                ),
                format!(
                    "Sound effects: {:02}%",
                    (audio_settings.sfx * 100.0).round()
                ),
                format!(
                    "Master volume: {:02}%",
                    (audio_settings.master * 100.0).round()
                ),
                format!(
                    "Mute audio: {}",
                    if audio_settings.muted { "ON" } else { "OFF" }
                ),
                "ENTER toggles selected option; left/right adjusts volume".into(),
                format!(
                    "Effective music output: {:.0}%",
                    audio_settings.effective_music_volume() * 100.0
                ),
                format!(
                    "Effective sound output: {:.0}%",
                    audio_settings.effective_sfx_volume() * 100.0
                ),
                "M toggles mute. C cycles 3 camera views".into(),
                "Lobby/store preview: Q / E or right-drag orbit".into(),
                "Lobby/store: wheel or - / + zoom preview".into(),
                "Race: - / + camera distance, V smoothing".into(),
                String::new(),
                "ESC returns to lobby".into(),
            ]
            .into_iter()
            .collect(),
        ),
        Page::Online => {
            let view = online.as_ref().map(|client| client.view());
            let room_state = online_race.as_deref();
            let status = view.map_or("OFFLINE", |view| match view.status {
                OnlineStatus::Offline => "SIGNED OUT",
                OnlineStatus::Authenticated => "SIGNED IN",
                OnlineStatus::InRoom => "IN ROOM",
            });
            let active_room = room_state
                .and_then(|state| state.active_room.as_ref())
                .or_else(|| view.and_then(|view| view.room.as_ref()));
            let room_text = active_room
                .map(|room| {
                    format!(
                        "Room {} · {} players · {} laps · {} live rivals",
                        room.code,
                        room.players.len(),
                        room.laps,
                        room_state.map_or(0, |state| state.remote_riders.len())
                    )
                })
                .unwrap_or_else(|| "No room joined".into());
            let invite_code_text = active_room
                .map(|room| room.code.as_str())
                .filter(|code| !code.is_empty())
                .unwrap_or(&frontend.online_room_code);
            let room_list = room_state
                .map(|state| state.rooms.as_slice())
                .or_else(|| view.map(|view| view.rooms.as_slice()));
            let public_text = room_list
                .map(|rooms| {
                    rooms
                        .iter()
                        .take(4)
                        .map(|room| room.code.as_str())
                        .collect::<Vec<_>>()
                        .join("   ")
                })
                .filter(|codes| !codes.is_empty())
                .unwrap_or_else(|| "No public rooms listed".into());
            let recent_chat = room_state
                .map(|state| {
                    state
                        .chat_log
                        .iter()
                        .rev()
                        .take(2)
                        .rev()
                        .map(|line| line.chars().take(48).collect::<String>())
                        .collect::<Vec<_>>()
                        .join("  |  ")
                })
                .filter(|chat| !chat.is_empty())
                .unwrap_or_else(|| "No chat messages yet".into());
            let server_notice = room_state
                .and_then(|state| state.last_notice.as_deref())
                .or_else(|| view.and_then(|view| view.last_error.as_deref()))
                .unwrap_or("");
            let pass = "*".repeat(frontend.online_password.chars().count());
            (
                "ONLINE PLAY".into(),
                vec![
                    format!("Connection: {status}"),
                    format!(
                        "Username (3–24 letters/numbers/_/-): {}",
                        frontend.online_username
                    ),
                    format!("Password (12+ bytes): {pass}"),
                    format!(
                        "Account action: {} (Tab changes mode)",
                        if frontend.online_signup {
                            "SIGN UP"
                        } else {
                            "LOG IN"
                        }
                    ),
                    if status == "SIGNED OUT" {
                        "SUBMIT ACCOUNT".into()
                    } else {
                        "SIGN OUT".into()
                    },
                    format!("Room name: {}", frontend.online_room_name),
                    format!(
                        "Room access: {} (Tab toggles)",
                        if frontend.online_public {
                            "PUBLIC"
                        } else {
                            "INVITE ONLY"
                        }
                    ),
                    "CREATE ROOM".into(),
                    format!("Invite code: {invite_code_text}"),
                    "JOIN INVITE CODE".into(),
                    "FIND PUBLIC ROOMS".into(),
                    format!("Chat message: {}", frontend.online_chat),
                    "SEND CHAT MESSAGE".into(),
                    "START ROOM (HOST)".into(),
                    "LEAVE ROOM".into(),
                    format!("Current room: {room_text}"),
                    format!("Public rooms: {public_text}"),
                    format!("Recent chat: {recent_chat}"),
                    if server_notice.is_empty() {
                        frontend.online_message.clone()
                    } else {
                        server_notice.to_owned()
                    },
                    "RETURN TO LOBBY".into(),
                    "Use arrows to select; type into the selected field; Backspace deletes.".into(),
                ],
            )
        }
        Page::Pause => (
            "RACE PAUSED".into(),
            [
                "",
                "RESUME RACE",
                "RESTART RACE",
                "RETURN TO LOBBY",
                "",
                "↑ ↓ browse   ENTER select",
            ]
            .map(str::to_owned)
            .to_vec(),
        ),
        Page::Race => (String::new(), vec![]),
    };
    let mut output = format!("{title}\n{}\n", "━".repeat(title.chars().count()));
    for (index, line) in lines.iter().enumerate() {
        if (frontend.page == Page::Lobby && (3..10).contains(&index))
            || (frontend.page == Page::Store
                && ((4..8).contains(&index) || (9..13).contains(&index)))
            || (frontend.page == Page::Pause && (1..4).contains(&index))
            || (frontend.page == Page::Settings && (0..5).contains(&index))
            || (frontend.page == Page::Online
                && matches!(
                    index,
                    1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 | 11 | 12 | 13 | 14 | 19
                ))
        {
            let option_index = if frontend.page == Page::Pause {
                index - 1
            } else if frontend.page == Page::Settings {
                index
            } else if frontend.page == Page::Online {
                match index {
                    1 => 0,
                    2 => 1,
                    3 => 2,
                    4 => 3,
                    5 => 4,
                    6 => 5,
                    7 => 6,
                    8 => 7,
                    9 => 8,
                    10 => 9,
                    11 => 10,
                    12 => 11,
                    13 => 12,
                    14 => 13,
                    _ => 14,
                }
            } else if frontend.page == Page::Store && index >= 9 {
                index - 5
            } else if frontend.page == Page::Lobby {
                index - 3
            } else {
                index - 4
            };
            output.push_str(if option_index == frontend.cursor {
                "  › "
            } else {
                "    "
            });
        } else {
            output.push_str("    ");
        }
        output.push_str(line);
        output.push('\n');
    }
    if **text != output {
        **text = output;
    }
}

fn store_option(
    equipped: usize,
    unlocked: &[bool; 4],
    index: usize,
    name: &str,
    price: u32,
) -> String {
    let state = if equipped == index {
        "EQUIPPED"
    } else if unlocked[index % 4] {
        "OWNED"
    } else {
        return format!("{}  {name:<12} {price} coins", index + 1);
    };
    format!("{}  {name:<10} {state}", index + 1)
}

fn leaf_color(index: usize) -> Color {
    [
        Color::srgb(0.36, 0.72, 0.26),
        Color::srgb(0.68, 0.44, 0.17),
        Color::srgb(0.19, 0.49, 0.31),
        Color::srgb(0.36, 0.78, 0.50),
    ][index]
}

fn vein_color(index: usize) -> Color {
    [
        Color::srgb(0.66, 0.86, 0.43),
        Color::srgb(0.95, 0.82, 0.44),
        Color::srgb(0.47, 0.78, 0.48),
        Color::srgb(0.70, 0.94, 0.70),
    ][index]
}

fn rider_color(index: usize) -> Color {
    [
        Color::srgb(0.85, 0.20, 0.20),
        Color::srgb(0.22, 0.60, 0.92),
        Color::srgb(0.94, 0.69, 0.16),
        Color::srgb(0.65, 0.30, 0.83),
    ][index]
}

fn reset_race(
    track: &Track,
    player: &mut Query<(&mut Racer, &mut Transform), With<PlayerRacer>>,
    rivals: &mut Query<(&mut Racer, &mut Transform), Without<PlayerRacer>>,
    state: &mut RaceState,
) {
    state.restart();
    if let Ok((mut player, mut transform)) = player.single_mut() {
        player.distance = 0.0;
        player.lateral = -7.5;
        player.vertical = 0.0;
        player.speed = START_SPEED;
        player.target_lateral = -7.5;
        player.target_vertical = 0.0;
        player.lap = 0;
        place_racer_transform(
            track.sample(player.distance),
            player.lateral,
            &mut transform,
        );
    }
    for (mut rival, mut transform) in rivals.iter_mut() {
        let slot = match rival.name {
            "WILLOW" => 1,
            "PIP" => 2,
            _ => 3,
        };
        rival.distance = -(slot as f32) * 3.0;
        rival.lateral = [-7.5, -2.5, 2.5, 7.5][slot];
        rival.vertical = 0.0;
        rival.speed = START_SPEED;
        rival.target_lateral = rival.lateral;
        rival.target_vertical = 0.0;
        rival.lap = 0;
        place_racer_transform(track.sample(rival.distance), rival.lateral, &mut transform);
    }
}

fn place_racer_transform(sample: TrackSample, lateral: f32, transform: &mut Transform) {
    let position = sample.pos + sample.right * lateral;
    *transform =
        Transform::from_translation(position).looking_at(position + sample.tangent, sample.up);
}
