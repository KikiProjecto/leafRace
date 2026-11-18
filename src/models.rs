use bevy::asset::RenderAssetUsages;
use bevy::camera::{primitives::Aabb, visibility::NoAutoAabb};
use bevy::ecs::query::QueryData;
use bevy::mesh::{Indices, PrimitiveTopology, VertexAttributeValues};
use bevy::prelude::*;

use crate::mechanics::RacerStatus;
use crate::race::{RaceState, RaceStep, Racer};
use crate::screens::{FrontEnd, Page};
use crate::textures::GameTextures;

#[derive(Component)]
pub struct PlayerLeaf;

#[derive(Component)]
pub struct PlayerLeafVeins;

#[derive(Component)]
pub struct PlayerRiderStyle;

pub struct RiderAppearance {
    pub shirt: Color,
    pub leaf_color: Color,
    pub player_rider: bool,
}

pub struct ModelPlugin;

impl Plugin for ModelPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, animate_riders.after(RaceStep));
    }
}

#[derive(Component)]
struct RiderMotion {
    kind: MotionKind,
    phase: f32,
    run_id: u64,
}

enum MotionKind {
    Leaf,
    Scarf,
}

impl RiderMotion {
    fn new(kind: MotionKind) -> Self {
        Self {
            kind,
            phase: 0.0,
            run_id: 0,
        }
    }
}

const SCARF_ANCHOR: Vec3 = Vec3::new(0.0, 1.34, 0.20);
const FLEX_UPLOAD_INTERVAL: f32 = 1.0 / 30.0;

#[derive(Component)]
struct LeafFlex {
    surfaces: [FlexSurface; 2],
    bends: Vec3,
    velocity: Vec3,
    upload_elapsed: f32,
    run_id: u64,
    hits_taken: u32,
}

impl LeafFlex {
    fn new(surfaces: [FlexSurface; 2]) -> Self {
        Self {
            surfaces,
            bends: Vec3::ZERO,
            velocity: Vec3::ZERO,
            upload_elapsed: FLEX_UPLOAD_INTERVAL,
            run_id: 0,
            hits_taken: 0,
        }
    }

    fn update(&mut self, sample: &FlexSample, meshes: &mut Assets<Mesh>) {
        if self.run_id != sample.run_id {
            self.run_id = sample.run_id;
            self.hits_taken = sample.hits_taken;
            self.bends = Vec3::ZERO;
            self.velocity = Vec3::ZERO;
            self.upload_elapsed = FLEX_UPLOAD_INTERVAL;
        }
        if self.hits_taken != sample.hits_taken {
            self.velocity.x -= 2.0;
            self.velocity.y += 1.2;
            self.velocity.z += 5.0 * sample.steer;
            self.hits_taken = sample.hits_taken;
        }

        // A damped spring carries velocity through rapid steering reversals.
        let target = Vec3::new(
            0.08 + 0.28 * sample.speed + 0.27 * sample.boost,
            0.12 * sample.speed + 0.39 * sample.lift + 0.26 * sample.boost,
            0.56 * sample.steer,
        );
        let displacement = self.bends - target;
        let spring_rate = 12.0;
        let impulse = self.velocity + displacement * spring_rate;
        let decay = (-spring_rate * sample.dt).exp();
        self.bends = target + (displacement + impulse * sample.dt) * decay;
        self.velocity = (self.velocity - impulse * spring_rate * sample.dt) * decay;

        self.upload_elapsed += sample.dt;
        if self.upload_elapsed < FLEX_UPLOAD_INTERVAL {
            return;
        }
        self.upload_elapsed %= FLEX_UPLOAD_INTERVAL;

        let amplitude = 0.09 + 0.09 * sample.speed + 0.08 * sample.boost;
        let (sine, cosine) = (2.0 * sample.phase).sin_cos();
        let wave = Vec2::new(sine, cosine) * amplitude;
        let bends = self.bends.clamp(Vec3::splat(-1.0), Vec3::splat(1.0));
        for surface in &self.surfaces {
            surface.upload(meshes, bends, wave);
        }
    }
}

struct FlexSample {
    dt: f32,
    phase: f32,
    speed: f32,
    steer: f32,
    lift: f32,
    boost: f32,
    hits_taken: u32,
    run_id: u64,
}

struct FlexSurface {
    handle: Handle<Mesh>,
    rest: Vec<FlexVertex>,
}

impl FlexSurface {
    fn new(meshes: &mut Assets<Mesh>, mesh: Mesh) -> Self {
        let rest = match (
            mesh.attribute(Mesh::ATTRIBUTE_POSITION),
            mesh.attribute(Mesh::ATTRIBUTE_NORMAL),
        ) {
            (
                Some(VertexAttributeValues::Float32x3(positions)),
                Some(VertexAttributeValues::Float32x3(normals)),
            ) => positions
                .iter()
                .zip(normals)
                .map(|(&point, &normal)| FlexVertex::new(Vec3::from_array(point), normal))
                .collect(),
            _ => Vec::new(),
        };
        Self {
            handle: meshes.add(mesh),
            rest,
        }
    }

    fn upload(&self, meshes: &mut Assets<Mesh>, bends: Vec3, wave: Vec2) {
        let Some(mut mesh) = meshes.get_mut(&self.handle) else {
            return;
        };
        if let Some(VertexAttributeValues::Float32x3(positions)) =
            mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
        {
            for (position, rest) in positions.iter_mut().zip(&self.rest) {
                position[1] = rest.height + rest.shape.dot(bends) + rest.wave.dot(wave);
            }
        }
        if let Some(VertexAttributeValues::Float32x3(normals)) =
            mesh.attribute_mut(Mesh::ATTRIBUTE_NORMAL)
        {
            for (normal, rest) in normals.iter_mut().zip(&self.rest) {
                let dx = rest.shape_dx.dot(bends) + rest.wave_dx.dot(wave);
                let dz = rest.shape_dz.dot(bends) + rest.wave_dz.dot(wave);
                let [x, y, z] = rest.normal;
                // Inverse transpose of the deformation: (x, y + height(x, z), z).
                *normal = Vec3::new(x - y * dx, y, z - y * dz)
                    .normalize_or(Vec3::Y)
                    .to_array();
            }
        }
    }
}

struct FlexVertex {
    height: f32,
    normal: [f32; 3],
    shape: Vec3,
    shape_dx: Vec3,
    shape_dz: Vec3,
    wave: Vec2,
    wave_dx: Vec2,
    wave_dz: Vec2,
}

impl FlexVertex {
    fn new(point: Vec3, normal: [f32; 3]) -> Self {
        const SPAN: f32 = 2.7;
        const LENGTH: f32 = 3.2;
        const WAVE_NUMBER: f32 = 1.25;

        let x = point.x / SPAN;
        let z = point.z / LENGTH;
        let x_squared = x * x;
        let x_squared_dx = 2.0 * x / SPAN;
        let tip = (-z).max(0.0);
        let (sin, cos) = (point.z * WAVE_NUMBER).sin_cos();
        let wave = Vec2::new(cos, -sin);
        let wave_dz = Vec2::new(-sin, -cos) * WAVE_NUMBER;
        Self {
            height: point.y,
            normal,
            shape: Vec3::new(x_squared, tip * tip, x * z),
            shape_dx: Vec3::new(x_squared_dx, 0.0, z / SPAN),
            shape_dz: Vec3::new(0.0, -2.0 * tip / LENGTH, x / LENGTH),
            wave: wave * x_squared,
            wave_dx: wave * x_squared_dx,
            wave_dz: wave_dz * x_squared,
        }
    }
}

#[derive(QueryData)]
#[query_data(mutable)]
struct MotionPart {
    parent: &'static ChildOf,
    motion: &'static mut RiderMotion,
    transform: &'static mut Transform,
    flex: Option<&'static mut LeafFlex>,
}

fn animate_riders(
    time: Res<Time>,
    frontend: Res<FrontEnd>,
    race: Option<Res<RaceState>>,
    racers: Query<(&Racer, Option<&RacerStatus>)>,
    mut parts: Query<MotionPart>,
    mut meshes: ResMut<Assets<Mesh>>,
) {
    if frontend.page == Page::Pause || race.as_ref().is_some_and(|state| state.finished) {
        return;
    }

    let dt = time.delta_secs().min(0.05);
    let run_id = race.as_ref().map_or(0, |state| state.run_id);
    for mut part in &mut parts {
        let Ok((racer, status)) = racers.get(part.parent.parent()) else {
            continue;
        };
        let (speed, steer, lift, boost, hits_taken) = if frontend.page == Page::Race {
            (
                (racer.speed / racer.max_speed.max(1.0)).clamp(0.0, 1.3),
                ((racer.target_lateral - racer.lateral) * 0.14).clamp(-1.0, 1.0),
                ((racer.target_vertical - racer.vertical) * 0.25).clamp(-1.0, 1.0),
                status.map_or(0.0, |status| f32::from(status.boost_remaining > 0.0)),
                status.map_or(0, |status| status.hits_taken),
            )
        } else {
            (0.0, 0.0, 0.0, 0.0, 0)
        };
        if part.motion.run_id != run_id {
            part.motion.run_id = run_id;
            part.motion.phase = 0.0;
        }
        part.motion.phase =
            (part.motion.phase + dt * (2.4 + 8.2 * speed)).rem_euclid(std::f32::consts::TAU);
        let phase = part.motion.phase + racer.phase;

        match part.motion.kind {
            MotionKind::Leaf => {
                let flutter = phase.sin() * (0.025 + 0.013 * speed);
                part.transform.rotation = Quat::from_euler(
                    EulerRot::XYZ,
                    flutter,
                    0.0,
                    (phase * 2.0).sin() * 0.02 - 0.035 * steer,
                );
                if let Some(mut flex) = part.flex {
                    flex.update(
                        &FlexSample {
                            dt,
                            phase,
                            speed,
                            steer,
                            lift,
                            boost,
                            hits_taken,
                            run_id,
                        },
                        &mut meshes,
                    );
                }
            }
            MotionKind::Scarf => {
                let pitch = (phase + 0.8).sin() * (0.08 + 0.10 * speed) - 0.10 * speed;
                let yaw = (phase * 2.0 + 1.6).sin() * 0.12 + 0.22 * steer;
                part.transform.rotation = Quat::from_euler(EulerRot::YXZ, yaw, pitch, 0.0);
                part.transform.scale.z = 1.0 + 0.18 * speed;
            }
        }
    }
}

// Leaf is 6.4 m long along +Z (stem side is +Z, tip is -Z).
pub fn spawn_rider(
    commands: &mut Commands,
    root: Entity,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    appearance: RiderAppearance,
    textures: &GameTextures,
) {
    let RiderAppearance {
        shirt,
        leaf_color,
        player_rider,
    } = appearance;
    let leaf = FlexSurface::new(meshes, leaf_mesh());
    let veins = FlexSurface::new(meshes, leaf_vein_mesh());
    let leaf_mesh = leaf.handle.clone();
    let vein_mesh = veins.handle.clone();
    let stem_mesh = meshes.add(Cylinder::new(0.12, 1.4));
    let body_mesh = meshes.add(Capsule3d::new(0.30, 0.55));
    let head_mesh = meshes.add(Sphere::new(0.28).mesh().ico(2).unwrap_or_else(|_| {
        Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        )
    }));
    let arm_mesh = meshes.add(Capsule3d::new(0.10, 0.50));
    let eye_mesh = meshes.add(Sphere::new(0.045).mesh().uv(12, 8));
    let smile_mesh = meshes.add(Cylinder::new(0.018, 0.12));
    let badge_mesh = meshes.add(Sphere::new(0.10).mesh().uv(12, 8));
    let scarf_mesh = meshes.add(scarf_mesh());
    let boot_mesh = meshes.add(Sphere::new(1.0).mesh().uv(12, 8));
    let seat_mesh = meshes.add(Capsule3d::new(0.27, 0.43));

    let leaf_mat = materials.add(StandardMaterial {
        base_color: leaf_color,
        base_color_texture: Some(textures.leaf.clone()),
        perceptual_roughness: 0.85,
        double_sided: true,
        cull_mode: None,
        ..default()
    });
    let stem_mat = materials.add(StandardMaterial {
        base_color: Color::srgb(0.34, 0.26, 0.14),
        base_color_texture: Some(textures.wood.clone()),
        perceptual_roughness: 0.9,
        ..default()
    });
    let shirt_mat = materials.add(StandardMaterial {
        base_color: shirt,
        base_color_texture: Some(textures.fabric.clone()),
        perceptual_roughness: 0.75,
        ..default()
    });
    let skin_mat = materials.add(StandardMaterial {
        base_color: Color::srgb(0.90, 0.74, 0.58),
        base_color_texture: Some(textures.skin.clone()),
        perceptual_roughness: 0.6,
        ..default()
    });
    let vein_mat = materials.add(StandardMaterial {
        base_color: Color::srgb(0.66, 0.86, 0.43),
        perceptual_roughness: 0.8,
        double_sided: true,
        cull_mode: None,
        ..default()
    });
    let dark_mat = materials.add(StandardMaterial {
        base_color: Color::srgb(0.08, 0.12, 0.10),
        perceptual_roughness: 0.7,
        ..default()
    });
    let badge_mat = materials.add(StandardMaterial {
        base_color: Color::srgb(0.95, 0.78, 0.25),
        metallic: 0.15,
        perceptual_roughness: 0.45,
        ..default()
    });
    let scarf_mat = materials.add(StandardMaterial {
        base_color: Color::srgb(0.98, 0.38, 0.12),
        base_color_texture: Some(textures.fabric.clone()),
        perceptual_roughness: 0.72,
        double_sided: true,
        cull_mode: None,
        ..default()
    });
    let leather_mat = materials.add(StandardMaterial {
        base_color: Color::srgb(0.26, 0.18, 0.12),
        base_color_texture: Some(textures.leather.clone()),
        perceptual_roughness: 0.77,
        ..default()
    });

    commands.entity(root).with_children(|p| {
        p.spawn((
            RiderMotion::new(MotionKind::Leaf),
            LeafFlex::new([leaf, veins]),
            Transform::default(),
            Visibility::default(),
        ))
        .with_children(|leaf_rig| {
            // Bounds include the full deformation envelope and keep ordinary culling.
            let bounds = Aabb::from_min_max(Vec3::new(-2.8, -2.6, -3.3), Vec3::new(2.8, 3.3, 3.3));
            let leaf = (
                Mesh3d(leaf_mesh),
                MeshMaterial3d(leaf_mat),
                bounds,
                NoAutoAabb,
            );
            let veins = (
                Mesh3d(vein_mesh),
                MeshMaterial3d(vein_mat),
                Transform::from_xyz(0.0, 0.035, 0.0),
                bounds,
                NoAutoAabb,
            );
            if player_rider {
                leaf_rig.spawn((leaf, PlayerLeaf));
                leaf_rig.spawn((veins, PlayerLeafVeins));
            } else {
                leaf_rig.spawn(leaf);
                leaf_rig.spawn(veins);
            }
            leaf_rig.spawn((
                Mesh3d(stem_mesh.clone()),
                MeshMaterial3d(stem_mat.clone()),
                Transform::from_xyz(0.0, 0.12, 3.6)
                    .with_rotation(Quat::from_rotation_x(std::f32::consts::FRAC_PI_2)),
            ));
        });
        p.spawn((
            Mesh3d(seat_mesh),
            MeshMaterial3d(leather_mat.clone()),
            Transform::from_xyz(0.0, 0.42, 0.23)
                .with_rotation(Quat::from_rotation_x(std::f32::consts::FRAC_PI_2))
                .with_scale(Vec3::new(1.0, 1.0, 0.45)),
        ));
        for x in [-0.24, 0.24] {
            p.spawn((
                Mesh3d(boot_mesh.clone()),
                MeshMaterial3d(leather_mat.clone()),
                Transform::from_xyz(x, 0.48, -0.31).with_scale(Vec3::new(0.14, 0.13, 0.27)),
            ));
        }
        p.spawn((
            Mesh3d(body_mesh),
            MeshMaterial3d(shirt_mat.clone()),
            Transform::from_xyz(0.0, 0.85, 0.2),
        ))
        .insert_if(PlayerRiderStyle, || player_rider);
        p.spawn((
            Mesh3d(head_mesh),
            MeshMaterial3d(skin_mat),
            Transform::from_xyz(0.0, 1.50, 0.1),
        ));
        // A simple, readable face and a stitched racing badge give the
        // capsule-built rider a little more character without a rig or texture.
        for x in [-0.09, 0.09] {
            p.spawn((
                Mesh3d(eye_mesh.clone()),
                MeshMaterial3d(dark_mat.clone()),
                Transform::from_xyz(x, 1.54, -0.155),
            ));
        }
        p.spawn((
            Mesh3d(smile_mesh),
            MeshMaterial3d(dark_mat),
            Transform::from_xyz(0.0, 1.39, -0.253)
                .with_rotation(Quat::from_rotation_z(std::f32::consts::FRAC_PI_2)),
        ));
        p.spawn((
            Mesh3d(badge_mesh),
            MeshMaterial3d(badge_mat),
            Transform::from_xyz(0.0, 0.98, -0.315).with_scale(Vec3::new(1.0, 0.8, 0.35)),
        ));
        // A bright ribbon trails behind the rider and stays readable at race distance.
        p.spawn((
            Mesh3d(scarf_mesh),
            MeshMaterial3d(scarf_mat),
            Transform::from_translation(SCARF_ANCHOR),
            RiderMotion::new(MotionKind::Scarf),
        ))
        .insert_if(PlayerRiderStyle, || player_rider);
        p.spawn((
            Mesh3d(arm_mesh.clone()),
            MeshMaterial3d(shirt_mat.clone()),
            Transform::from_xyz(-0.40, 1.05, -0.05).with_rotation(Quat::from_euler(
                EulerRot::XYZ,
                -0.9,
                0.0,
                -0.5,
            )),
        ))
        .insert_if(PlayerRiderStyle, || player_rider);
        p.spawn((
            Mesh3d(arm_mesh),
            MeshMaterial3d(shirt_mat),
            Transform::from_xyz(0.40, 1.05, -0.05).with_rotation(Quat::from_euler(
                EulerRot::XYZ,
                -0.9,
                0.0,
                0.5,
            )),
        ))
        .insert_if(PlayerRiderStyle, || player_rider);
        // Stem tip held in hands.
        p.spawn((
            Mesh3d(stem_mesh.clone()),
            MeshMaterial3d(stem_mat),
            Transform::from_xyz(0.0, 0.55, 1.2).with_rotation(Quat::from_rotation_x(1.1)),
        ));
    });
}

fn scarf_mesh() -> Mesh {
    let path = [
        Vec3::new(0.0, 1.34, 0.20),
        Vec3::new(-0.02, 1.47, 0.43),
        Vec3::new(0.10, 1.42, 0.68),
        Vec3::new(0.24, 1.57, 0.94),
        Vec3::new(0.18, 1.62, 1.18),
    ];
    let half_widths = [0.13, 0.12, 0.095, 0.065, 0.015];
    let mut positions = Vec::with_capacity(path.len() * 2);
    let mut indices = Vec::with_capacity((path.len() - 1) * 6);
    let mut uvs = Vec::with_capacity(path.len() * 2);

    for (i, (point, half_width)) in path.into_iter().zip(half_widths).enumerate() {
        let point = point - SCARF_ANCHOR;
        positions.push((point - Vec3::X * half_width).to_array());
        positions.push((point + Vec3::X * half_width).to_array());
        let v = i as f32 / (path.len() - 1) as f32;
        uvs.extend([[0.0, v], [1.0, v]]);
    }
    for i in 0..path.len() - 1 {
        let a = (i * 2) as u32;
        let b = a + 1;
        let c = a + 2;
        let d = a + 3;
        indices.extend([a, c, b, b, c, d]);
    }

    let mut normals = vec![Vec3::ZERO; positions.len()];
    for triangle in indices.as_chunks::<3>().0 {
        let a = triangle[0] as usize;
        let b = triangle[1] as usize;
        let c = triangle[2] as usize;
        let pa = Vec3::from_array(positions[a]);
        let pb = Vec3::from_array(positions[b]);
        let pc = Vec3::from_array(positions[c]);
        let normal = (pb - pa).cross(pc - pa);
        normals[a] += normal;
        normals[b] += normal;
        normals[c] += normal;
    }

    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_NORMAL,
        normals
            .into_iter()
            .map(|normal| normal.normalize_or_zero().to_array())
            .collect::<Vec<_>>(),
    );
    mesh.insert_indices(Indices::U32(indices));
    mesh
}

fn leaf_mesh() -> Mesh {
    let nx = 25usize;
    let nz = 49usize;
    let mut positions = Vec::with_capacity(nx * nz);
    let mut normals = Vec::with_capacity(nx * nz);
    let mut uvs = Vec::with_capacity(nx * nz);
    let mut indices = Vec::new();

    for iz in 0..nz {
        let v = iz as f32 / (nz - 1) as f32;
        let z = -3.2 + 6.4 * v;
        let width = 2.7 * (std::f32::consts::PI * v).sin().max(0.0).powf(0.6);
        for ix in 0..nx {
            let u = ix as f32 / (nx - 1) as f32;
            let xn = u * 2.0 - 1.0;
            let x = xn * width;
            let y = 0.45 * xn * xn + 0.35 * (std::f32::consts::PI * v).sin();
            positions.push([x, y, z]);
            // Approximate the normal of the cambered surface rather than
            // leaving the whole leaf visibly flat under directional light.
            let dydx = 0.9 * xn / width.max(0.05);
            let dydz = 0.35 * std::f32::consts::PI / 6.4 * (std::f32::consts::PI * v).cos();
            normals.push(Vec3::new(-dydx, 1.0, -dydz).normalize().to_array());
            uvs.push([u, v]);
        }
    }
    for iz in 0..nz - 1 {
        for ix in 0..nx - 1 {
            let a = (iz * nx + ix) as u32;
            let b = a + 1;
            let c = a + nx as u32;
            let d = c + 1;
            // CCW seen from above (+Y).
            indices.extend([a, c, b, b, c, d]);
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

fn leaf_vein_mesh() -> Mesh {
    let mut positions = Vec::<[f32; 3]>::new();
    let mut indices = Vec::<u32>::new();

    let center: Vec<Vec3> = (0..65)
        .map(|i| {
            let v = 0.035 + 0.93 * i as f32 / 64.0;
            let z = -3.2 + 6.4 * v;
            Vec3::new(0.0, leaf_height(0.0, z) + 0.022, z)
        })
        .collect();
    append_vein(&center, 0.045, &mut positions, &mut indices);

    for i in 0..19 {
        let v = 0.12 + i as f32 * 0.042;
        let z0 = -3.2 + 6.4 * v;
        let width = leaf_width(v) * 0.82;
        for side in [-1.0_f32, 1.0] {
            let path: Vec<Vec3> = (0..6)
                .map(|step| {
                    let f = step as f32 / 5.0;
                    let z = z0 + side * 0.16 * f;
                    let x = side * width * f;
                    Vec3::new(x, leaf_height(x, z) + 0.025, z)
                })
                .collect();
            append_vein(&path, 0.024, &mut positions, &mut indices);
        }
    }

    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    );
    // Veins follow the leaf's camber, so give their ribbons surface normals
    // instead of lighting every triangle as if it were a flat horizontal plane.
    let mut normal_sums = vec![Vec3::ZERO; positions.len()];
    for triangle in indices.as_chunks::<3>().0 {
        let a = triangle[0] as usize;
        let b = triangle[1] as usize;
        let c = triangle[2] as usize;
        let pa = Vec3::from_array(positions[a]);
        let pb = Vec3::from_array(positions[b]);
        let pc = Vec3::from_array(positions[c]);
        let normal = (pb - pa).cross(pc - pa);
        normal_sums[a] += normal;
        normal_sums[b] += normal;
        normal_sums[c] += normal;
    }
    let normals = normal_sums
        .into_iter()
        .map(|normal| normal.normalize_or_zero().to_array())
        .collect::<Vec<_>>();
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_indices(Indices::U32(indices));
    mesh
}

fn append_vein(path: &[Vec3], width: f32, positions: &mut Vec<[f32; 3]>, indices: &mut Vec<u32>) {
    for (i, point) in path.iter().enumerate() {
        let tangent = if i + 1 < path.len() {
            path[i + 1] - *point
        } else {
            *point - path[i - 1]
        };
        let side = Vec3::new(-tangent.z, 0.0, tangent.x).normalize_or_zero() * width;
        positions.push((*point - side).to_array());
        positions.push((*point + side).to_array());
    }

    let base = (positions.len() - path.len() * 2) as u32;
    for i in 0..path.len() - 1 {
        let a = base + (i * 2) as u32;
        let b = a + 1;
        let c = a + 2;
        let d = a + 3;
        indices.extend([a, b, c, b, d, c]);
    }
}

fn leaf_width(v: f32) -> f32 {
    2.7 * (std::f32::consts::PI * v).sin().max(0.0).powf(0.6)
}

fn leaf_height(x: f32, z: f32) -> f32 {
    let v = ((z + 3.2) / 6.4).clamp(0.0, 1.0);
    let width = leaf_width(v).max(0.05);
    let xn = (x / width).clamp(-1.0, 1.0);
    0.45 * xn * xn + 0.35 * (std::f32::consts::PI * v).sin()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn motion_test_app(page: Page, speed: f32) -> (App, Entity) {
        let mut app = App::new();
        let mut clock = Time::<()>::default();
        clock.advance_by(Duration::from_secs_f32(0.02));
        let frontend = FrontEnd { page, ..default() };
        app.insert_resource(clock)
            .insert_resource(frontend)
            .insert_resource(RaceState::default())
            .init_resource::<Assets<Mesh>>()
            .add_systems(Update, animate_riders);
        let racer = app
            .world_mut()
            .spawn(Racer {
                name: "TEST",
                distance: 0.0,
                lateral: 0.0,
                vertical: 0.0,
                speed,
                target_lateral: 0.0,
                target_vertical: 0.0,
                max_speed: 76.0,
                phase: 0.0,
                lap: 0,
            })
            .insert(RacerStatus::default())
            .id();
        let part = app
            .world_mut()
            .spawn((
                ChildOf(racer),
                RiderMotion::new(MotionKind::Leaf),
                Transform::default(),
            ))
            .id();
        (app, part)
    }

    fn samples(meshes: &Assets<Mesh>, handle: &Handle<Mesh>) -> (Vec<[f32; 3]>, Vec<[f32; 3]>) {
        let mesh = meshes.get(handle).expect("sample mesh");
        let Some(VertexAttributeValues::Float32x3(positions)) =
            mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            panic!("positions must be present");
        };
        let Some(VertexAttributeValues::Float32x3(normals)) =
            mesh.attribute(Mesh::ATTRIBUTE_NORMAL)
        else {
            panic!("normals must be present");
        };
        (positions.clone(), normals.clone())
    }

    fn flex_test_mesh(height: f32) -> Mesh {
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        );
        mesh.insert_attribute(
            Mesh::ATTRIBUTE_POSITION,
            vec![[0.0, height, 0.0], [2.0, height, 0.0], [0.0, height, -3.0]],
        );
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0, 1.0, 0.0]; 3]);
        mesh
    }

    fn attach_flex(app: &mut App, part: Entity) -> [Handle<Mesh>; 2] {
        let [blade, vein] = {
            let mut meshes = app.world_mut().resource_mut::<Assets<Mesh>>();
            [
                FlexSurface::new(&mut meshes, flex_test_mesh(0.0)),
                FlexSurface::new(&mut meshes, flex_test_mesh(0.06)),
            ]
        };
        let handles = [blade.handle.clone(), vein.handle.clone()];
        app.world_mut()
            .entity_mut(part)
            .insert(LeafFlex::new([blade, vein]));
        handles
    }

    #[test]
    fn flex_moves_blade_and_vein_together_and_pauses_mid_motion() {
        let (mut app, part) = motion_test_app(Page::Race, 76.0);
        let [blade_handle, vein_handle] = attach_flex(&mut app, part);

        for _ in 0..8 {
            app.update();
        }

        let meshes = app.world().resource::<Assets<Mesh>>();
        let (positions, normals) = samples(meshes, &blade_handle);
        let (vein_positions, vein_normals) = samples(meshes, &vein_handle);
        assert_eq!(positions[0], [0.0, 0.0, 0.0]);
        assert!(positions[1][1].abs() > 0.02, "span bends");
        assert!(positions[2][1].abs() > 0.02, "tip bends");
        assert!(normals[1][0].abs() > 0.02, "new surface has a slope");
        for (i, normal) in normals.iter().enumerate() {
            assert!((Vec3::from_array(*normal).length() - 1.0).abs() < 1e-5);
            assert_eq!(vein_normals[i], *normal);
            assert!((vein_positions[i][1] - positions[i][1] - 0.06).abs() < 1e-5);
        }

        app.world_mut().resource_mut::<FrontEnd>().page = Page::Pause;
        for _ in 0..8 {
            app.update();
        }
        let after_pause = samples(app.world().resource::<Assets<Mesh>>(), &blade_handle);
        assert_eq!(after_pause, (positions, normals));
    }

    #[test]
    fn boost_adds_flex_and_new_run_resets_motion() {
        let (mut normal, normal_part) = motion_test_app(Page::Race, 76.0);
        let (mut boosted, boosted_part) = motion_test_app(Page::Race, 76.0);
        attach_flex(&mut normal, normal_part);
        attach_flex(&mut boosted, boosted_part);
        let racer = boosted
            .world()
            .get::<ChildOf>(boosted_part)
            .expect("rider parent")
            .parent();
        boosted
            .world_mut()
            .get_mut::<RacerStatus>(racer)
            .expect("rider status")
            .boost_remaining = 1.0;

        for _ in 0..8 {
            normal.update();
            boosted.update();
        }

        let normal_height = normal
            .world()
            .get::<LeafFlex>(normal_part)
            .expect("normal leaf")
            .bends
            .x;
        let boosted_height = boosted
            .world()
            .get::<LeafFlex>(boosted_part)
            .expect("boosted leaf")
            .bends
            .x;
        assert!(boosted_height > normal_height);

        let phase_before_reset = boosted
            .world()
            .get::<RiderMotion>(boosted_part)
            .expect("rider motion")
            .phase;
        boosted.world_mut().resource_mut::<RaceState>().run_id += 1;
        boosted.update();
        let phase_after_reset = boosted
            .world()
            .get::<RiderMotion>(boosted_part)
            .expect("rider motion")
            .phase;
        assert!(phase_after_reset < phase_before_reset);
        assert_eq!(
            boosted
                .world()
                .get::<LeafFlex>(boosted_part)
                .expect("boosted leaf")
                .run_id,
            1
        );
    }

    #[test]
    fn flutter_runs_faster_at_race_speed_and_freezes_when_paused() {
        let (mut idle, idle_part) = motion_test_app(Page::Lobby, 0.0);
        let (mut racing, race_part) = motion_test_app(Page::Race, 76.0);
        let (mut paused, paused_part) = motion_test_app(Page::Pause, 76.0);
        idle.update();
        racing.update();
        paused.update();
        let idle_phase = idle
            .world()
            .get::<RiderMotion>(idle_part)
            .expect("idle part")
            .phase;
        let race_phase = racing
            .world()
            .get::<RiderMotion>(race_part)
            .expect("race part")
            .phase;
        let pause_phase = paused
            .world()
            .get::<RiderMotion>(paused_part)
            .expect("pause part")
            .phase;
        assert!(race_phase > idle_phase);
        assert!(idle_phase > 0.0);
        assert_eq!(pause_phase, 0.0);
    }

    #[test]
    fn scarf_has_uvs_and_valid_normals_for_textured_rendering() {
        let mesh = scarf_mesh();
        let Some(VertexAttributeValues::Float32x2(uvs)) = mesh.attribute(Mesh::ATTRIBUTE_UV_0)
        else {
            panic!("scarf must have texture coordinates");
        };
        let Some(VertexAttributeValues::Float32x3(normals)) =
            mesh.attribute(Mesh::ATTRIBUTE_NORMAL)
        else {
            panic!("scarf must have normals");
        };
        assert_eq!(uvs.len(), mesh.count_vertices());
        assert_eq!(normals.len(), mesh.count_vertices());
        for normal in normals {
            let length = Vec3::from_array(*normal).length();
            assert!((length - 1.0).abs() < 0.001);
        }
    }
}
