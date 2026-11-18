use bevy::prelude::*;

use crate::mechanics::RacerStatus;
use crate::obstacles::HazardWarning;
use crate::progression::{CareerProgress, RaceOptions};
use crate::race::{PlayerRacer, RaceState, Racer};
use crate::screens::{FrontEnd, Page};

#[derive(Component)]
struct RaceHud;

#[derive(Component)]
struct FinishBanner;

#[derive(Component)]
struct RaceControls;

#[derive(Component)]
pub(crate) struct RaceHudPanel;

pub struct HudPlugin;

impl Plugin for HudPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Startup, spawn_hud)
            .add_systems(Update, update_hud.after(crate::camera::CameraStep));
    }
}

fn spawn_hud(mut commands: Commands) {
    commands
        .spawn((
            RaceHudPanel,
            Node {
                position_type: PositionType::Absolute,
                top: px(18),
                left: px(18),
                min_width: px(320),
                padding: UiRect::axes(px(22), px(18)),
                flex_direction: FlexDirection::Column,
                row_gap: px(7),
                border_radius: BorderRadius::all(px(10)),
                ..default()
            },
            BackgroundColor(Color::srgba(0.025, 0.08, 0.09, 0.78)),
            BorderColor::all(Color::srgba(0.48, 0.91, 0.60, 0.7)),
        ))
        .with_children(|panel| {
            panel.spawn((
                RaceHud,
                Text::new(""),
                TextFont {
                    font_size: FontSize::Px(20.0),
                    ..default()
                },
                TextColor(Color::srgb(0.91, 0.97, 0.87)),
            ));
            panel.spawn((
                RaceControls,
                Text::new(
                    "W accelerate   S brake\nA / D steer   Space rise   Shift dive\nC camera view   V camera assist",
                ),
                TextFont {
                    font_size: FontSize::Px(15.0),
                    ..default()
                },
                TextColor(Color::srgb(0.60, 0.84, 0.72)),
            ));
        });

    commands.spawn((
        FinishBanner,
        Text::new(""),
        TextFont {
            font_size: FontSize::Px(54.0),
            ..default()
        },
        TextColor(Color::srgb(0.94, 0.98, 0.78)),
        TextLayout::justify(Justify::Center),
        Node {
            position_type: PositionType::Absolute,
            top: percent(38),
            width: percent(100),
            ..default()
        },
    ));
}

#[allow(clippy::too_many_arguments)]
fn update_hud(
    state: Res<RaceState>,
    options: Res<RaceOptions>,
    progress: Res<CareerProgress>,
    frontend: Res<FrontEnd>,
    player: Query<(&Racer, &RacerStatus), With<PlayerRacer>>,
    warning: Option<Res<HazardWarning>>,
    mut hud: Query<&mut Text, (With<RaceHud>, Without<FinishBanner>)>,
    mut banner: Query<&mut Text, (With<FinishBanner>, Without<RaceHud>)>,
    mut panel_visibility: Query<&mut Visibility, (With<RaceHudPanel>, Without<FinishBanner>)>,
    mut banner_visibility: Query<&mut Visibility, (With<FinishBanner>, Without<RaceHudPanel>)>,
    camera: Query<&crate::camera::CameraRig>,
) {
    let in_race = frontend.page == Page::Race;
    if let Ok(mut visibility) = panel_visibility.single_mut() {
        *visibility = if in_race && frontend.show_race_hud {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
    }
    if let Ok(mut visibility) = banner_visibility.single_mut() {
        *visibility = if in_race && state.finished {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
    }
    let Ok((racer, racer_status)) = player.single() else {
        return;
    };
    let total_laps = u32::from(options.laps);
    let lap = (state.lap + 1).min(total_laps);
    let place = state.place;

    if let Ok(mut text) = hud.single_mut() {
        let hazard = warning
            .as_ref()
            .and_then(|warning| warning.next)
            .filter(|hazard| hazard.active)
            .map(|hazard| {
                format!(
                    "HAZARD: {} in {:03.0} m · {}",
                    hazard.label, hazard.ahead, hazard.advice
                )
            })
            .unwrap_or_default();
        let s = format!(
            "SKY CIRCUIT\n{}\nLAP  {:02}/{:02}       POSITION  {:02}/{:02}\nSPEED  {:03.0} km/h    ENERGY  {:03.0}%\nWEAPON  {}\nCOINS  {}       POINTS  {}\nCHECKPOINT  {}/{}\n{}\nCAMERA  {}",
            racer.name,
            lap,
            total_laps,
            place,
            state.racers,
            racer.speed * 3.6,
            racer_status.energy,
            racer_status.selected_weapon.label(),
            progress.coins,
            progress.points,
            progress.checkpoint.saturating_add(1),
            progress.checkpoint_count,
            if hazard.is_empty() {
                racer_status.notice
            } else {
                &hazard
            },
            camera
                .single()
                .map(|rig| rig.mode().label())
                .unwrap_or("Third person back")
        );
        if **text != s {
            **text = s;
        }
    }
    if let Ok(mut text) = banner.single_mut() {
        let s = if state.finished {
            format!("FINISH!\n{place}{} PLACE", ordinal_suffix(place))
        } else {
            String::new()
        };
        if **text != s {
            **text = s;
        }
    }
}

fn ordinal_suffix(place: usize) -> &'static str {
    match (place % 10, place % 100) {
        (1, 11) | (2, 12) | (3, 13) => "TH",
        (1, _) => "ST",
        (2, _) => "ND",
        (3, _) => "RD",
        _ => "TH",
    }
}
