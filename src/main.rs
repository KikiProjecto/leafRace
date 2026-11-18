mod ai;
mod audio;
mod camera;
mod combat;
mod hud;
mod mechanics;
mod models;
mod obstacles;
mod online;
mod online_race;
mod player;
mod progression;
mod race;
mod screens;
mod textures;
mod track;

use bevy::prelude::*;

fn main() {
    App::new()
        .insert_resource(ClearColor(Color::srgb(0.55, 0.74, 0.88)))
        .insert_resource(GlobalAmbientLight {
            color: Color::srgb(0.76, 0.86, 1.0),
            brightness: 160.0,
            ..default()
        })
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title: "Leaf Race".into(),
                resolution: (1440, 900).into(),
                ..default()
            }),
            ..default()
        }))
        .add_plugins((
            online::OnlineClientPlugin,
            online_race::OnlineRacePlugin,
            textures::TexturePlugin,
            audio::LeafAudioPlugin,
            track::TrackPlugin,
            race::RacePlugin,
            combat::CombatPlugin,
            obstacles::ObstaclePlugin,
            progression::ProgressionPlugin,
            screens::ScreensPlugin,
            camera::ChaseCameraPlugin,
            hud::HudPlugin,
            models::ModelPlugin,
        ))
        .run();
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::input::keyboard::Key;
    use bevy::input::mouse::{MouseMotion, MouseScrollPixelsPerLine, MouseWheel};
    use bevy::time::TimeUpdateStrategy;

    #[test]
    fn game_starts_pauses_and_cycles_every_camera_without_a_window() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<ButtonInput<KeyCode>>()
            .init_resource::<ButtonInput<Key>>()
            .init_resource::<ButtonInput<MouseButton>>()
            .init_resource::<MouseScrollPixelsPerLine>()
            .add_message::<MouseMotion>()
            .add_message::<MouseWheel>()
            .insert_resource(ClearColor(Color::srgb(0.55, 0.74, 0.88)))
            .insert_resource(Assets::<Image>::default())
            .insert_resource(Assets::<Mesh>::default())
            .insert_resource(Assets::<StandardMaterial>::default())
            .insert_resource(TimeUpdateStrategy::ManualDuration(
                std::time::Duration::from_secs_f32(1.0 / 60.0),
            ))
            .add_plugins((
                textures::TexturePlugin,
                audio::LeafAudioPlugin,
                track::TrackPlugin,
                race::RacePlugin,
                combat::CombatPlugin,
                obstacles::ObstaclePlugin,
                progression::ProgressionPlugin,
                online_race::OnlineRacePlugin,
                screens::ScreensPlugin,
                camera::ChaseCameraPlugin,
                hud::HudPlugin,
                models::ModelPlugin,
            ));

        app.update();
        assert_eq!(
            app.world().resource::<screens::FrontEnd>().page,
            screens::Page::Lobby
        );
        for _ in 0..6 {
            press(&mut app, KeyCode::ArrowDown);
        }
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.world().resource::<screens::FrontEnd>().page,
            screens::Page::Online
        );
        press(&mut app, KeyCode::Escape);
        assert_eq!(
            app.world().resource::<screens::FrontEnd>().page,
            screens::Page::Lobby
        );
        press(&mut app, KeyCode::ArrowDown);
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.world().resource::<screens::FrontEnd>().page,
            screens::Page::Store
        );
        for _ in 0..4 {
            press(&mut app, KeyCode::ArrowDown);
        }
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.world()
                .resource::<progression::CareerProgress>()
                .equipped_rider,
            0
        );
        assert_eq!(
            app.world().resource::<progression::CareerProgress>().coins,
            1_200
        );
        press(&mut app, KeyCode::Escape);
        let player = {
            let world = app.world_mut();
            world
                .query_filtered::<Entity, With<race::PlayerRacer>>()
                .single(world)
                .expect("player exists")
        };
        assert_eq!(
            app.world()
                .get::<race::Racer>(player)
                .expect("racer")
                .distance,
            0.0
        );

        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.world().resource::<screens::FrontEnd>().page,
            screens::Page::Race
        );
        let distance = app
            .world()
            .get::<race::Racer>(player)
            .expect("racer")
            .distance;
        assert!(distance > 0.0);

        press(&mut app, KeyCode::KeyC);
        assert_mode(&mut app, camera::RaceCameraMode::FirstPerson);
        press(&mut app, KeyCode::KeyC);
        assert_mode(&mut app, camera::RaceCameraMode::ThirdPersonFront);
        press(&mut app, KeyCode::KeyC);
        assert_mode(&mut app, camera::RaceCameraMode::ThirdPersonBack);

        press(&mut app, KeyCode::Escape);
        let paused_distance = app
            .world()
            .get::<race::Racer>(player)
            .expect("racer")
            .distance;
        app.update();
        assert_eq!(
            app.world()
                .get::<race::Racer>(player)
                .expect("racer")
                .distance,
            paused_distance
        );
        press(&mut app, KeyCode::ArrowDown);
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.world().resource::<screens::FrontEnd>().page,
            screens::Page::Race
        );
        assert!(
            app.world()
                .get::<race::Racer>(player)
                .expect("racer")
                .distance
                < paused_distance
        );
    }

    fn press(app: &mut App, key: KeyCode) {
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(key);
        app.update();
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .release(key);
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .clear();
    }

    fn assert_mode(app: &mut App, expected: camera::RaceCameraMode) {
        let world = app.world_mut();
        let mut rigs = world.query::<&camera::CameraRig>();
        assert_eq!(rigs.single(world).expect("camera").mode(), expected);
    }
}
