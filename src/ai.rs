use bevy::prelude::*;

use crate::race::{MAX_LATERAL, PlayerRacer, Racer};
use crate::screens::{FrontEnd, Page};
use crate::track::Track;

pub fn ai_controls(
    time: Res<Time>,
    track: Res<Track>,
    frontend: Res<FrontEnd>,
    mut query: Query<&mut Racer, Without<PlayerRacer>>,
) {
    if frontend.page != Page::Race {
        return;
    }
    let dt = time.delta_secs();
    let t = time.elapsed_secs();

    for mut racer in &mut query {
        // Weave across the lane plus a slow hunt back to centre.
        let weave = (t * 0.55 + racer.phase).sin();
        racer.target_lateral =
            (racer.lateral * 0.85 + weave * 7.0 * 0.15).clamp(-MAX_LATERAL, MAX_LATERAL);
        racer.target_vertical = (t * 0.8 + racer.phase * 1.7).sin() * 2.2;

        // Slow down where the track bends.
        let here = track.sample(racer.distance).tangent;
        let ahead = track.sample(racer.distance + 70.0).tangent;
        let alignment = here.dot(ahead).clamp(0.0, 1.0);
        let target_speed = racer.max_speed * (0.70 + 0.30 * alignment);
        racer.speed += (target_speed - racer.speed) * (1.0 - (-1.5 * dt).exp());
    }
}
