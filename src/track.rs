use bevy::asset::RenderAssetUsages;
use bevy::math::Affine2;
use bevy::mesh::{Indices, PrimitiveTopology, VertexAttributeValues};
use bevy::prelude::*;

use crate::textures::GameTextures;

pub const WIDTH: f32 = 26.0;
const RAW_PER_SEGMENT: usize = 24;
const SAMPLES: usize = 512;

#[derive(Clone, Copy)]
pub struct TrackSample {
    pub pos: Vec3,
    pub tangent: Vec3,
    pub right: Vec3,
    pub up: Vec3,
}

#[derive(Resource)]
pub struct Track {
    pub samples: Vec<TrackSample>,
    pub length: f32,
}

impl Track {
    fn build() -> Self {
        let controls = [
            Vec3::new(0.0, 110.0, 0.0),
            Vec3::new(320.0, 150.0, 60.0),
            Vec3::new(540.0, 120.0, 360.0),
            Vec3::new(360.0, 90.0, 640.0),
            Vec3::new(0.0, 130.0, 720.0),
            Vec3::new(-330.0, 165.0, 560.0),
            Vec3::new(-540.0, 110.0, 260.0),
            Vec3::new(-310.0, 85.0, 10.0),
        ];

        let n = controls.len();
        let mut raw = Vec::with_capacity(n * RAW_PER_SEGMENT);
        for i in 0..n {
            let p0 = controls[(i + n - 1) % n];
            let p1 = controls[i];
            let p2 = controls[(i + 1) % n];
            let p3 = controls[(i + 2) % n];
            for s in 0..RAW_PER_SEGMENT {
                let t = s as f32 / RAW_PER_SEGMENT as f32;
                raw.push(catmull_rom(p0, p1, p2, p3, t));
            }
        }

        let mut arc = Vec::with_capacity(raw.len() + 1);
        arc.push(0.0);
        for i in 0..raw.len() {
            let a = raw[i];
            let b = raw[(i + 1) % raw.len()];
            arc.push(arc[i] + a.distance(b));
        }
        let total = arc.last().copied().unwrap_or(1.0).max(1.0);

        let mut points = Vec::with_capacity(SAMPLES);
        let mut j = 0;
        for i in 0..SAMPLES {
            let target = total * i as f32 / SAMPLES as f32;
            while j + 1 < arc.len() - 1 && arc[j + 1] < target {
                j += 1;
            }
            let span = arc[j + 1] - arc[j];
            let f = if span > 1e-6 {
                (target - arc[j]) / span
            } else {
                0.0
            };
            points.push(raw[j].lerp(raw[(j + 1) % raw.len()], f));
        }

        let mut samples = Vec::with_capacity(SAMPLES);
        for i in 0..SAMPLES {
            let prev = points[(i + SAMPLES - 1) % SAMPLES];
            let next = points[(i + 1) % SAMPLES];
            let tangent = (next - prev).normalize_or_zero();
            let right = tangent.cross(Vec3::Y).normalize_or_zero();
            let up = right.cross(tangent).normalize_or_zero();
            samples.push(TrackSample {
                pos: points[i],
                tangent,
                right,
                up,
            });
        }

        Self {
            samples,
            length: total,
        }
    }

    pub fn sample(&self, distance: f32) -> TrackSample {
        let count = self.samples.len();
        let position = distance.rem_euclid(self.length) / self.length * count as f32;
        let index = position.floor() as usize;
        let start = self.samples[index % count];
        let end = self.samples[(index + 1) % count];
        let fraction = position.fract();
        let tangent = start.tangent.lerp(end.tangent, fraction).normalize();
        let right = tangent.cross(Vec3::Y).normalize();
        TrackSample {
            pos: start.pos.lerp(end.pos, fraction),
            tangent,
            right,
            up: right.cross(tangent),
        }
    }
}

fn catmull_rom(p0: Vec3, p1: Vec3, p2: Vec3, p3: Vec3, t: f32) -> Vec3 {
    let t2 = t * t;
    let t3 = t2 * t;
    0.5 * (2.0 * p1
        + (p2 - p0) * t
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2
        + (3.0 * p1 - p0 - 3.0 * p2 + p3) * t3)
}

pub struct TrackPlugin;

impl Plugin for TrackPlugin {
    fn build(&self, app: &mut App) {
        app.insert_resource(Track::build())
            .add_systems(Startup, (spawn_track, spawn_environment));
    }
}

fn spawn_track(
    mut commands: Commands,
    track: Res<Track>,
    textures: Res<GameTextures>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let road = materials.add(StandardMaterial {
        base_color: Color::srgb(0.84, 0.68, 0.44),
        base_color_texture: Some(textures.deck.clone()),
        perceptual_roughness: 0.9,
        ..default()
    });
    let marking = materials.add(StandardMaterial {
        base_color: Color::srgb(0.98, 0.88, 0.58),
        perceptual_roughness: 0.72,
        cull_mode: None,
        ..default()
    });
    let gate = materials.add(StandardMaterial {
        base_color: Color::srgb(0.64, 0.42, 0.24),
        base_color_texture: Some(textures.wood.clone()),
        perceptual_roughness: 0.7,
        ..default()
    });
    let trim = materials.add(StandardMaterial {
        base_color: Color::srgb(0.84, 0.56, 0.26),
        perceptual_roughness: 0.64,
        ..default()
    });
    let banner = materials.add(StandardMaterial {
        base_color: Color::srgb(0.22, 0.48, 0.37),
        perceptual_roughness: 0.9,
        ..default()
    });
    let checker = materials.add(StandardMaterial {
        base_color: Color::WHITE,
        perceptual_roughness: 0.85,
        ..default()
    });

    commands.spawn((
        Mesh3d(meshes.add(ribbon_mesh(&track, false))),
        MeshMaterial3d(road),
        Name::new("Timber deck"),
    ));
    commands.spawn((
        Mesh3d(meshes.add(ribbon_mesh(&track, true))),
        MeshMaterial3d(gate.clone()),
        Name::new("Deck fascia and underside"),
    ));
    commands.spawn((
        Mesh3d(meshes.add(track_markings_mesh(&track))),
        MeshMaterial3d(marking),
        Name::new("Track markings"),
    ));
    commands.spawn((
        Mesh3d(meshes.add(start_checker_mesh(&track))),
        MeshMaterial3d(checker),
        Name::new("Start finish checker"),
    ));

    let post = meshes.add(Cuboid::new(1.1, 10.6, 1.2));
    let beam = meshes.add(Cuboid::new(WIDTH + 3.6, 0.9, 1.4));
    let cap = meshes.add(Cuboid::new(1.55, 0.7, 1.55));
    let pennant = meshes.add(Cuboid::new(6.8, 1.4, 0.20));
    let crest = meshes.add(Cuboid::new(0.85, 0.85, 0.40));
    let gates = (track.length / 160.0).ceil().max(1.0) as usize;
    for i in 0..gates {
        let d = track.length * i as f32 / gates as f32;
        let s = track.sample(d);
        let rot = Transform::from_translation(s.pos)
            .looking_at(s.pos + s.tangent, s.up)
            .rotation;
        commands
            .spawn((
                Transform::from_translation(s.pos).with_rotation(rot),
                Visibility::default(),
                Name::new(if i == 0 { "Start gate" } else { "Gate" }),
            ))
            .with_children(|p| {
                let height = if i == 0 { 11.0 } else { 8.0 };
                for x in [-(WIDTH * 0.5 + 0.55), WIDTH * 0.5 + 0.55] {
                    p.spawn((
                        Mesh3d(post.clone()),
                        MeshMaterial3d(gate.clone()),
                        Transform::from_xyz(x, (height - 2.7) * 0.5, 0.0).with_scale(Vec3::new(
                            1.0,
                            (height + 2.7) / 10.6,
                            1.0,
                        )),
                    ));
                    p.spawn((
                        Mesh3d(cap.clone()),
                        MeshMaterial3d(trim.clone()),
                        Transform::from_xyz(x, height + 0.55, 0.0),
                    ));
                }
                p.spawn((
                    Mesh3d(beam.clone()),
                    MeshMaterial3d(gate.clone()),
                    Transform::from_xyz(0.0, height, 0.0),
                ));
                if i == 0 {
                    p.spawn((
                        Mesh3d(pennant.clone()),
                        MeshMaterial3d(banner.clone()),
                        Transform::from_xyz(0.0, height - 0.75, 0.0),
                    ));
                    for x in [-1.65, 0.0, 1.65] {
                        p.spawn((
                            Mesh3d(crest.clone()),
                            MeshMaterial3d(trim.clone()),
                            Transform::from_xyz(x, height - 0.75, 0.0)
                                .with_rotation(Quat::from_rotation_z(std::f32::consts::FRAC_PI_4)),
                        ));
                    }
                }
            });
    }
}

fn ribbon_mesh(track: &Track, fascia: bool) -> Mesh {
    let count = track.samples.len();
    let half = WIDTH * 0.5;
    let repeats = (track.length / 18.0).round();
    let depth = 1.6;
    let top = [([-half, 0.0], [half, 0.0], Vec2::Y, 2.0)];
    let sides = [
        ([half, 0.0], [half, -depth], Vec2::X, 1.0),
        ([half, -depth], [-half, -depth], Vec2::NEG_Y, 2.0),
        ([-half, -depth], [-half, 0.0], Vec2::NEG_X, 1.0),
    ];
    let faces = if fascia {
        sides.as_slice()
    } else {
        top.as_slice()
    };
    let mut positions = Vec::with_capacity((count + 1) * 2 * faces.len());
    let mut normals = Vec::with_capacity(positions.capacity());
    let mut uvs = Vec::with_capacity(positions.capacity());
    let mut indices = Vec::with_capacity(count * 6 * faces.len());

    for &(start, end, normal, across) in faces {
        let base = positions.len() as u32;
        for i in 0..=count {
            let sample = track.samples[i % count];
            let v = i as f32 / count as f32 * repeats;
            for ([x, y], u) in [(start, 0.0), (end, across)] {
                positions.push((sample.pos + sample.right * x + sample.up * y).to_array());
                normals.push((sample.right * normal.x + sample.up * normal.y).to_array());
                uvs.push([u, v]);
            }
        }
        for i in 0..count as u32 {
            let a = base + i * 2;
            indices.extend([a, a + 1, a + 2, a + 1, a + 3, a + 2]);
        }
    }

    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    mesh.insert_indices(Indices::U32(indices));
    mesh
}

fn track_markings_mesh(track: &Track) -> Mesh {
    let count = track.samples.len();
    let mut positions = Vec::with_capacity(count * 4 + 1024);
    let mut normals = Vec::with_capacity(count * 4 + 1024);
    let mut uvs = Vec::with_capacity(count * 4 + 1024);
    let mut indices = Vec::with_capacity(count * 12 + 1536);
    let half = WIDTH * 0.5;

    for (i, sample) in track.samples.iter().enumerate() {
        let progress = i as f32 / count as f32;
        for side in [-1.0_f32, 1.0] {
            let center = side * (half - 0.55);
            let left = sample.pos + sample.right * (center - 0.16) + sample.up * 0.12;
            let right = sample.pos + sample.right * (center + 0.16) + sample.up * 0.12;
            positions.extend([left.to_array(), right.to_array()]);
            normals.extend([sample.up.to_array(), sample.up.to_array()]);
            uvs.extend([[0.0, progress], [1.0, progress]]);
        }
    }

    for i in 0..count {
        let next = (i + 1) % count;
        for side in 0..2 {
            let a = (i * 4 + side * 2) as u32;
            let b = a + 1;
            let c = (next * 4 + side * 2) as u32;
            let d = c + 1;
            indices.extend([a, b, c, b, d, c]);
        }
    }

    let dash_length = 7.0;
    let dash_spacing = 30.0;
    let dash_count = (track.length / dash_spacing).floor() as usize;
    for dash in 0..dash_count {
        let start = track.sample(dash as f32 * dash_spacing);
        let end = track.sample(dash as f32 * dash_spacing + dash_length);
        let base = positions.len() as u32;
        let half_width = 0.13;
        positions.extend([
            (start.pos - start.right * half_width + start.up * 0.14).to_array(),
            (start.pos + start.right * half_width + start.up * 0.14).to_array(),
            (end.pos - end.right * half_width + end.up * 0.14).to_array(),
            (end.pos + end.right * half_width + end.up * 0.14).to_array(),
        ]);
        normals.extend([
            start.up.to_array(),
            start.up.to_array(),
            end.up.to_array(),
            end.up.to_array(),
        ]);
        uvs.extend([[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]]);
        indices.extend([base, base + 1, base + 2, base + 1, base + 3, base + 2]);
    }

    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    mesh.insert_indices(Indices::U32(indices));
    mesh
}

fn start_checker_mesh(track: &Track) -> Mesh {
    let mut positions = Vec::with_capacity(104);
    let mut normals = Vec::with_capacity(104);
    let mut uvs = Vec::with_capacity(104);
    let mut colors = Vec::with_capacity(104);
    let mut indices = Vec::with_capacity(156);
    let columns = 13;
    let tile = WIDTH / columns as f32;
    for row in 0..2 {
        let start = track.sample(row as f32 * tile);
        let end = track.sample((row + 1) as f32 * tile);
        for column in 0..columns {
            let left = -WIDTH * 0.5 + column as f32 * tile;
            let right = left + tile;
            let base = positions.len() as u32;
            for (sample, lateral) in [(start, left), (start, right), (end, left), (end, right)] {
                positions.push((sample.pos + sample.right * lateral + sample.up * 0.19).to_array());
                normals.push(sample.up.to_array());
            }
            let color = if (row + column) % 2 == 0 {
                [0.95, 0.91, 0.74, 1.0]
            } else {
                [0.10, 0.16, 0.13, 1.0]
            };
            colors.extend([color; 4]);
            uvs.extend([[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]]);
            indices.extend([base, base + 1, base + 2, base + 1, base + 3, base + 2]);
        }
    }
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, colors);
    mesh.insert_indices(Indices::U32(indices));
    mesh
}

fn spawn_environment(
    mut commands: Commands,
    track: Res<Track>,
    textures: Res<GameTextures>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let ground = materials.add(StandardMaterial {
        base_color: Color::srgb(0.39, 0.52, 0.34),
        base_color_texture: Some(textures.ground.clone()),
        uv_transform: Affine2::from_scale(Vec2::splat(240.0)),
        perceptual_roughness: 1.0,
        ..default()
    });
    commands.spawn((
        Mesh3d(meshes.add(Plane3d::default().mesh().size(9000.0, 9000.0))),
        MeshMaterial3d(ground),
        Transform::from_xyz(0.0, -20.0, 350.0),
        Name::new("Ground"),
    ));

    let cloud = materials.add(StandardMaterial {
        base_color: Color::srgb(0.95, 0.96, 1.0),
        emissive: LinearRgba::rgb(0.18, 0.22, 0.25),
        perceptual_roughness: 1.0,
        ..default()
    });
    let cloud_mesh = meshes.add(cloud_bank_mesh());
    for i in 0..20 {
        let a = i as f32 * 2.399_963;
        let radius = 420.0 + (i as f32 * 47.0) % 820.0;
        let pos = Vec3::new(
            a.cos() * radius,
            20.0 + (i % 5) as f32 * 31.0,
            350.0 + a.sin() * radius,
        );
        let scale = 0.74 + (i % 4) as f32 * 0.27;
        commands.spawn((
            Mesh3d(cloud_mesh.clone()),
            MeshMaterial3d(cloud.clone()),
            Transform::from_translation(pos)
                .with_scale(Vec3::splat(scale))
                .with_rotation(Quat::from_rotation_y(a)),
            Name::new("Cloud bank"),
        ));
    }

    let rock = materials.add(StandardMaterial {
        base_color: Color::srgb(0.51, 0.52, 0.48),
        base_color_texture: Some(textures.stone.clone()),
        perceptual_roughness: 0.95,
        ..default()
    });
    let bark = materials.add(StandardMaterial {
        base_color: Color::srgb(0.54, 0.37, 0.24),
        base_color_texture: Some(textures.wood.clone()),
        perceptual_roughness: 0.96,
        ..default()
    });
    let foliage = [
        Color::srgb(0.32, 0.54, 0.32),
        Color::srgb(0.42, 0.63, 0.34),
        Color::srgb(0.56, 0.64, 0.32),
    ]
    .map(|base_color| {
        materials.add(StandardMaterial {
            base_color,
            base_color_texture: Some(textures.foliage.clone()),
            perceptual_roughness: 0.95,
            ..default()
        })
    });
    let rock_mesh = meshes.add(rock_spire_mesh());
    let trunk_mesh = meshes.add(
        ConicalFrustum {
            radius_top: 0.52,
            radius_bottom: 1.75,
            height: 1.0,
        }
        .mesh()
        .resolution(8)
        .build(),
    );
    let crown_mesh = meshes.add(tree_crown_mesh());
    let groves = (track.length / 154.0).round() as usize;
    for i in 0..groves {
        let sample = track.sample(track.length * (i as f32 + 0.32) / groves as f32);
        let side = if i % 2 == 0 { 1.0 } else { -1.0 };
        let offset = 47.0 + (i % 4) as f32 * 9.0;
        let grove = sample.pos + sample.right * (side * offset) - Vec3::Y * 35.0;
        let heading = i as f32 * 2.399_963;
        commands.spawn((
            Mesh3d(rock_mesh.clone()),
            MeshMaterial3d(rock.clone()),
            Transform::from_translation(grove)
                .with_scale(Vec3::new(19.0, 30.0, 15.5))
                .with_rotation(Quat::from_rotation_y(heading)),
            Name::new("Floating grove"),
        ));
        for (dx, dz, height) in [(-5.5, 2.5, 24.0), (1.0, -3.8, 31.0), (5.0, 2.6, 21.5)] {
            let base = grove + Vec3::new(dx, 22.2, dz);
            let trunk_height = height * 0.76;
            commands.spawn((
                Mesh3d(trunk_mesh.clone()),
                MeshMaterial3d(bark.clone()),
                Transform::from_translation(base + Vec3::Y * (trunk_height * 0.5))
                    .with_scale(Vec3::new(1.0, trunk_height, 1.0)),
                Name::new("Pine trunk"),
            ));
            commands.spawn((
                Mesh3d(crown_mesh.clone()),
                MeshMaterial3d(foliage[(i + (height as usize)) % foliage.len()].clone()),
                Transform::from_translation(base + Vec3::Y * (height * 0.44))
                    .with_scale(Vec3::new(height * 0.21, height, height * 0.20))
                    .with_rotation(Quat::from_rotation_y(heading + dz)),
                Name::new("Pine crown"),
            ));
        }
    }

    commands.spawn((
        DirectionalLight {
            illuminance: 12000.0,
            color: Color::srgb(1.0, 0.91, 0.77),
            shadow_maps_enabled: true,
            ..default()
        },
        bevy::light::CascadeShadowConfigBuilder {
            num_cascades: 3,
            maximum_distance: 240.0,
            ..default()
        }
        .build(),
        Transform::from_xyz(200.0, 400.0, 100.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));
    commands.spawn((
        DirectionalLight {
            illuminance: 3500.0,
            shadow_maps_enabled: false,
            ..default()
        },
        Transform::from_xyz(-200.0, 150.0, -100.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));
}

fn rock_spire_mesh() -> Mesh {
    let mut mesh = Sphere::new(1.0)
        .mesh()
        .ico(1)
        .unwrap_or_else(|_| Sphere::new(1.0).mesh().uv(12, 8));
    if let Some(VertexAttributeValues::Float32x3(positions)) =
        mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
    {
        for vertex in positions {
            let [x, y, z] = *vertex;
            let noise = (x * 7.9 + y * 5.7 + z * 9.1).sin();
            let taper = (0.72 + y * 0.34) * (1.0 + noise * 0.14);
            let height = if y > 0.0 { y.min(0.81) } else { y * 1.5 };
            *vertex = [x * taper + y * 0.13, height, z * taper + y * 0.10];
        }
    }
    mesh.duplicate_vertices();
    mesh.compute_flat_normals();
    mesh
}

fn tree_crown_mesh() -> Mesh {
    let tiers = [
        (0.19, 1.0, 0.12, 0.38),
        (0.34, 0.78, 0.10, 0.34),
        (0.49, 0.58, 0.02, 0.31),
    ];
    let mut prototype = None::<Mesh>;
    for (height, bottom, top, length) in tiers {
        let tier = ConicalFrustum {
            radius_top: top,
            radius_bottom: bottom,
            height: length,
        }
        .mesh()
        .resolution(9)
        .build()
        .transformed_by(Transform::from_xyz(0.0, height, 0.0));
        if let Some(mesh) = &mut prototype {
            mesh.merge(&tier).expect("matching foliage mesh attributes");
        } else {
            prototype = Some(tier);
        }
    }
    prototype.expect("at least one crown tier")
}

fn cloud_bank_mesh() -> Mesh {
    let puff = Sphere::new(1.0).mesh().uv(14, 10);
    let scaled = |x, y, z, width, height, depth| {
        puff.clone().transformed_by(
            Transform::from_xyz(x, y, z).with_scale(Vec3::new(width, height, depth)),
        )
    };
    let mut bank = scaled(0.0, 0.0, 0.0, 48.0, 14.0, 31.0);
    for lobe in [
        scaled(-35.0, -2.0, 3.0, 33.0, 10.0, 23.0),
        scaled(23.0, 7.0, -4.0, 35.0, 18.0, 26.0),
        scaled(48.0, -2.0, 0.0, 28.0, 9.0, 20.0),
    ] {
        bank.merge(&lobe).expect("matching cloud mesh attributes");
    }
    bank
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_are_closed_and_evenly_spaced() {
        let track = Track::build();
        assert!(track.length > 1000.0, "length = {}", track.length);
        assert_eq!(track.samples.len(), SAMPLES);

        let step = track.length / SAMPLES as f32;
        for i in 0..SAMPLES {
            let a = track.samples[i];
            let b = track.samples[(i + 1) % SAMPLES];
            let gap = a.pos.distance(b.pos);
            assert!(
                (gap - step).abs() < step * 0.05,
                "gap {gap} at {i}, step {step}"
            );
            assert!(a.tangent.length() > 0.99, "tangent at {i} {}", a.tangent);
            assert!(a.up.length() > 0.99, "up at {i} {}", a.up);
        }
    }

    #[test]
    fn sample_wraps_by_distance() {
        let track = Track::build();
        let first = track.sample(0.0).pos;
        let wrapped = track.sample(track.length).pos;
        let negative = track.sample(-track.length * 0.5).pos;
        assert!(first.distance(wrapped) < 1.0);
        assert!(first.distance(negative) > 1.0);
    }

    #[test]
    fn sample_interpolates_position_and_orthonormal_frame() {
        let track = Track::build();
        let step = track.length / track.samples.len() as f32;
        let index = 79;
        let start = track.samples[index];
        let end = track.samples[index + 1];
        let middle = track.sample((index as f32 + 0.5) * step);
        assert!(middle.pos.distance(start.pos.lerp(end.pos, 0.5)) < 0.001);
        assert!(middle.pos.distance(start.pos) > step * 0.4);
        assert!((middle.tangent.length() - 1.0).abs() < 0.0001);
        assert!((middle.right.length() - 1.0).abs() < 0.0001);
        assert!((middle.up.length() - 1.0).abs() < 0.0001);
        assert!(middle.tangent.dot(middle.right).abs() < 0.0001);
        assert!(middle.tangent.dot(middle.up).abs() < 0.0001);
    }

    #[test]
    fn interpolation_is_continuous_across_finish() {
        let track = Track::build();
        let epsilon = 0.01;
        let before = track.sample(track.length - epsilon);
        let negative = track.sample(-epsilon);
        let after = track.sample(epsilon);
        assert!(before.pos.distance(negative.pos) < 0.001);
        assert!(before.pos.distance(after.pos) < 0.03);
        assert!(before.tangent.dot(after.tangent) > 0.9999);
    }
}
