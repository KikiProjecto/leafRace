use std::f32::consts::TAU;

use bevy::{
    asset::RenderAssetUsages,
    image::{ImageAddressMode, ImageSampler, ImageSamplerDescriptor},
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
};

#[derive(Resource)]
pub struct GameTextures {
    pub leaf: Handle<Image>,
    pub fabric: Handle<Image>,
    pub wood: Handle<Image>,
    pub leather: Handle<Image>,
    pub skin: Handle<Image>,
    pub deck: Handle<Image>,
    pub stone: Handle<Image>,
    pub ground: Handle<Image>,
    pub foliage: Handle<Image>,
}

pub struct TexturePlugin;

impl Plugin for TexturePlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(PreStartup, generate_textures);
    }
}

fn generate_textures(mut commands: Commands, mut images: ResMut<Assets<Image>>) {
    use Surface::*;
    commands.insert_resource(GameTextures {
        leaf: images.add(paint(Leaf)),
        fabric: images.add(paint(Fabric)),
        wood: images.add(paint(Wood)),
        leather: images.add(paint(Leather)),
        skin: images.add(paint(Skin)),
        deck: images.add(paint(Deck)),
        stone: images.add(paint(Stone)),
        ground: images.add(paint(Ground)),
        foliage: images.add(paint(Foliage)),
    });
}

#[derive(Clone, Copy)]
enum Surface {
    Leaf,
    Fabric,
    Wood,
    Leather,
    Skin,
    Deck,
    Stone,
    Ground,
    Foliage,
}

impl Surface {
    fn color(self, u: f32, v: f32) -> [f32; 3] {
        use Surface::*;
        let broad = noise(u, v, 4);
        let medium = noise(u, v, 12);
        let fine = noise(u, v, 64);
        match self {
            Leaf => {
                let edge = ((u - 0.5).abs() * 2.0).powf(3.0);
                let fiber = wave(v * 29.0 + (u - 0.5).abs() * 13.0 + medium * 0.45);
                let midrib = (1.0 - (u - 0.5).abs() * 38.0).max(0.0);
                let value = 0.74 + broad * 0.13 + fiber * 0.07 + midrib * 0.13 - edge * 0.16;
                [value * (0.93 + v * 0.07), value, value * (0.84 + v * 0.12)]
            }
            Fabric => {
                let weave = wave(u * 48.0) * wave(v * 48.0);
                gray(0.82 + weave * 0.10 + medium * 0.07)
            }
            Wood => {
                let grain = wave(u * 17.0 + broad * 1.4 + medium * 0.32);
                let value = 0.68 + grain * 0.20 + fine * 0.11;
                [value, value * 0.94, value * 0.83]
            }
            Leather => gray(0.72 + medium * 0.10 + fine.powi(2) * 0.16),
            Skin => {
                let value = 0.91 + broad * 0.06 + fine * 0.025;
                [value, value * (0.96 + medium * 0.04), value * 0.93]
            }
            Deck => {
                let seam = 1.0 - (u * 6.0).fract().min(1.0 - (u * 6.0).fract()) * 28.0;
                let band = wave(u * 38.0 + medium * 0.5);
                let value = 0.71 + band * 0.13 + broad * 0.14 + fine * 0.07 - seam.max(0.0) * 0.24;
                [value, value * 0.93, value * 0.77]
            }
            Stone => {
                let strata = wave(v * 5.0 + u * 2.0 + broad * 1.3 + medium * 0.35);
                let value = 0.57 + strata * 0.15 + medium * 0.16 + fine * 0.12;
                [value * 0.97, value, value * 0.94]
            }
            Ground => {
                let value = 0.61 + broad * 0.24 + medium * 0.11 + fine * 0.05;
                [
                    value * (0.85 + broad * 0.13),
                    value,
                    value * (0.70 + medium * 0.13),
                ]
            }
            Foliage => {
                let patches = (medium * 0.65 + fine * 0.35).powf(0.65);
                let value = 0.58 + patches * 0.28 + broad * 0.12;
                [value * (0.87 + broad * 0.10), value, value * 0.79]
            }
        }
    }
}

fn paint(surface: Surface) -> Image {
    const SIZE: u32 = 256;
    let mut data = Vec::with_capacity((SIZE * SIZE * 6) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let u = (x as f32 + 0.5) / SIZE as f32;
            let v = (y as f32 + 0.5) / SIZE as f32;
            data.extend(
                surface
                    .color(u, v)
                    .map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8),
            );
            data.push(255);
        }
    }

    // World textures need mipmaps to keep distant scenery and road grain stable.
    let mut previous_start = 0;
    let mut previous_size = SIZE as usize;
    while previous_size > 1 {
        let next_start = data.len();
        let size = previous_size / 2;
        for y in 0..size {
            for x in 0..size {
                let pixel = previous_start + (y * 2 * previous_size + x * 2) * 4;
                for channel in 0..3 {
                    let top = pixel + channel;
                    let bottom = top + previous_size * 4;
                    let average = [top, top + 4, bottom, bottom + 4]
                        .map(|i| srgb_decode(data[i] as f32 / 255.0))
                        .iter()
                        .sum::<f32>()
                        * 0.25;
                    data.push((srgb_encode(average) * 255.0).round() as u8);
                }
                data.push(255);
            }
        }
        previous_start = next_start;
        previous_size = size;
    }

    let mut image = Image::new_uninit(
        Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );
    image.data = Some(data);
    image.texture_descriptor.mip_level_count = SIZE.ilog2() + 1;
    let mut sampler = ImageSamplerDescriptor::linear();
    if !matches!(surface, Surface::Leaf | Surface::Skin) {
        sampler.set_address_mode(ImageAddressMode::Repeat);
    }
    sampler.set_anisotropic_filter(4);
    image.sampler = ImageSampler::Descriptor(sampler);
    image
}

fn gray(value: f32) -> [f32; 3] {
    [value; 3]
}

fn wave(cycles: f32) -> f32 {
    0.5 + 0.5 * (cycles * TAU).sin()
}

fn srgb_decode(value: f32) -> f32 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn srgb_encode(value: f32) -> f32 {
    if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

fn noise(u: f32, v: f32, cells: i32) -> f32 {
    let x = u * cells as f32;
    let y = v * cells as f32;
    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let smooth = |t: f32| t * t * (3.0 - 2.0 * t);
    let sample = |x: i32, y: i32| {
        let x = x.rem_euclid(cells) as u32;
        let y = y.rem_euclid(cells) as u32;
        let mut hash = x.wrapping_mul(0x9E37_79B9) ^ y.wrapping_mul(0x85EB_CA6B);
        hash = (hash ^ (hash >> 16)).wrapping_mul(0x7FEB_352D);
        (hash ^ (hash >> 15)) as f32 / u32::MAX as f32
    };
    let top = sample(ix, iy).lerp(sample(ix + 1, iy), smooth(x.fract()));
    let bottom = sample(ix, iy + 1).lerp(sample(ix + 1, iy + 1), smooth(x.fract()));
    top.lerp(bottom, smooth(y.fract()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_surface_has_complete_opaque_mipmaps() {
        use Surface::*;
        for surface in [
            Leaf, Fabric, Wood, Leather, Skin, Deck, Stone, Ground, Foliage,
        ] {
            let image = paint(surface);
            let data = image.data.as_ref().expect("texture data");
            let expected_bytes = (0..9)
                .map(|level| (256_usize >> level).pow(2) * 4)
                .sum::<usize>();
            assert_eq!(image.texture_descriptor.mip_level_count, 9);
            assert_eq!(data.len(), expected_bytes);
            assert!(data.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255));
            assert!(
                data.as_chunks::<4>()
                    .0
                    .iter()
                    .any(|pixel| pixel[0] != data[0])
            );
        }
    }

    #[test]
    fn repeating_surface_noise_has_no_boundary_seam() {
        for cells in [4, 12, 64] {
            for v in [0.0, 0.17, 0.5, 0.83, 1.0] {
                assert!((noise(0.0, v, cells) - noise(1.0, v, cells)).abs() < 0.0001);
                assert!((noise(v, 0.0, cells) - noise(v, 1.0, cells)).abs() < 0.0001);
            }
        }
    }
}
