//! Procedural music and sound effects for Leaf Race.
//!
//! All audio is synthesized as samples, so the game does not need to download or
//! bundle third-party audio files. The generated loop uses a light four-chord
//! progression, soft plucks, bass, and restrained percussion.

use std::time::Duration;

use bevy::audio::{
    AddAudioSource, AudioSink, AudioSinkPlayback, ChannelCount, Decodable, PlaybackSettings,
    SampleRate, Source, Volume,
};
use bevy::prelude::*;
use bevy::reflect::TypePath;

use crate::race::RaceState;
use crate::screens::{FrontEnd, Page};

const SAMPLE_RATE_HZ: u32 = 44_100;
const SAMPLE_RATE: f32 = SAMPLE_RATE_HZ as f32;
const TAU: f32 = std::f32::consts::TAU;

/// User-facing software mixer. Values use a perceptual squared curve.
#[derive(Resource, Debug, Clone, Copy)]
pub struct AudioSettings {
    pub master: f32,
    pub music: f32,
    pub sfx: f32,
    pub muted: bool,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            master: 0.78,
            music: 0.78,
            sfx: 0.82,
            muted: false,
        }
    }
}

impl AudioSettings {
    pub fn set_master(&mut self, value: f32) {
        self.master = value.clamp(0.0, 1.0);
    }

    pub fn set_music(&mut self, value: f32) {
        self.music = value.clamp(0.0, 1.0);
    }

    pub fn set_sfx(&mut self, value: f32) {
        self.sfx = value.clamp(0.0, 1.0);
    }

    pub fn toggle_mute(&mut self) {
        self.muted = !self.muted;
    }

    pub fn effective_music_volume(self) -> f32 {
        self.music_gain() * self.master_gain()
    }

    pub fn effective_sfx_volume(self) -> f32 {
        self.sfx_gain() * self.master_gain()
    }

    fn master_gain(self) -> f32 {
        if self.muted {
            0.0
        } else {
            self.master * self.master
        }
    }

    fn music_gain(self) -> f32 {
        self.music * self.music
    }

    fn sfx_gain(self) -> f32 {
        self.sfx * self.sfx
    }
}

/// Gameplay events that should be audible. UI and game systems can write this
/// message instead of knowing how sounds are generated or mixed.
#[derive(Message, Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCue {
    MenuMove,
    MenuConfirm,
    Boost,
    Guard,
    AcornBolt,
    ThornMine,
    PollenPulse,
    HazardHit,
    Checkpoint,
    LapPassed,
    RaceFinished,
}

pub struct LeafAudioPlugin;

impl Plugin for LeafAudioPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<AudioSettings>()
            .add_message::<AudioCue>();
        // Headless test apps may use MinimalPlugins without an audio device.
        // Keep message writers usable there without registering audio systems.
        if app.is_plugin_added::<bevy::audio::AudioPlugin>() {
            app.add_audio_source::<SynthAudio>()
                .add_systems(Startup, start_music)
                .add_systems(Update, (play_cues, update_mix));
        }
    }
}

#[derive(Asset, TypePath)]
struct SynthAudio {
    pattern: Pattern,
    seed: u32,
}

impl SynthAudio {
    fn new(pattern: Pattern, seed: u32) -> Self {
        Self { pattern, seed }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pattern {
    MenuMusic,
    RaceMusic,
    ResultsMusic,
    MenuMove,
    Confirm,
    Boost,
    Guard,
    Bolt,
    Mine,
    Pulse,
    Impact,
    Lap,
    Checkpoint,
    Finish,
}

impl Pattern {
    fn duration(self) -> Option<f32> {
        match self {
            Self::MenuMusic | Self::RaceMusic | Self::ResultsMusic => None,
            Self::MenuMove => Some(0.10),
            Self::Confirm => Some(0.22),
            Self::Boost => Some(0.42),
            Self::Guard => Some(0.38),
            Self::Bolt => Some(0.24),
            Self::Mine => Some(0.34),
            Self::Pulse => Some(0.42),
            Self::Impact => Some(0.28),
            Self::Lap => Some(0.46),
            Self::Checkpoint => Some(0.64),
            Self::Finish => Some(1.15),
        }
    }
}

struct SynthDecoder {
    pattern: Pattern,
    seed: u32,
    position: u64,
    sample_rate: SampleRate,
    duration_samples: Option<u64>,
}

impl SynthDecoder {
    fn new(pattern: Pattern, seed: u32) -> Self {
        let sample_rate =
            SampleRate::new(SAMPLE_RATE_HZ).expect("the fixed audio sample rate is supported");
        let duration_samples = pattern
            .duration()
            .map(|seconds| (seconds * SAMPLE_RATE) as u64);
        Self {
            pattern,
            seed,
            position: 0,
            sample_rate,
            duration_samples,
        }
    }
}

impl Iterator for SynthDecoder {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        if self
            .duration_samples
            .is_some_and(|duration| self.position >= duration)
        {
            return None;
        }
        let seconds = self.position as f32 / SAMPLE_RATE;
        let sample = match self.pattern {
            Pattern::MenuMusic | Pattern::RaceMusic | Pattern::ResultsMusic => {
                music_sample(self.pattern, seconds)
            }
            _ => cue_sample(self.pattern, seconds, self.seed),
        };
        self.position += 1;
        Some(sample.clamp(-0.85, 0.85))
    }
}

impl Source for SynthDecoder {
    fn current_span_len(&self) -> Option<usize> {
        self.duration_samples
            .map(|duration| duration.saturating_sub(self.position) as usize)
    }

    fn channels(&self) -> ChannelCount {
        ChannelCount::new(1).expect("mono is a supported channel count")
    }

    fn sample_rate(&self) -> SampleRate {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        self.duration_samples
            .map(|samples| Duration::from_secs_f32(samples as f32 / SAMPLE_RATE))
    }
}

impl Decodable for SynthAudio {
    type Decoder = SynthDecoder;

    fn decoder(&self) -> Self::Decoder {
        SynthDecoder::new(self.pattern, self.seed)
    }
}

#[derive(Component)]
struct MusicTrack(Pattern);

#[derive(Component)]
struct MixRoute {
    music: bool,
    base_gain: f32,
    current_gain: f32,
}

type AudioMixQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static mut MixRoute,
        &'static mut PlaybackSettings,
        Option<&'static mut AudioSink>,
        Option<&'static MusicTrack>,
    ),
>;

fn start_music(mut commands: Commands, mut audio: ResMut<Assets<SynthAudio>>) {
    for (pattern, name) in [
        (Pattern::MenuMusic, "Canopy lobby music"),
        (Pattern::RaceMusic, "Canopy race music"),
        (Pattern::ResultsMusic, "Canopy results music"),
    ] {
        let handle = audio.add(SynthAudio::new(pattern, 0));
        commands.spawn((
            Name::new(name),
            AudioPlayer(handle),
            PlaybackSettings::LOOP.with_volume(Volume::Linear(0.0)),
            MusicTrack(pattern),
            MixRoute {
                music: true,
                base_gain: 0.30,
                current_gain: 0.0,
            },
        ));
    }
}

fn play_cues(
    mut commands: Commands,
    mut cues: MessageReader<AudioCue>,
    mut audio: ResMut<Assets<SynthAudio>>,
    mut next_seed: Local<u32>,
) {
    for cue in cues.read().take(8) {
        let pattern = match cue {
            AudioCue::MenuMove => Pattern::MenuMove,
            AudioCue::MenuConfirm => Pattern::Confirm,
            AudioCue::Boost => Pattern::Boost,
            AudioCue::Guard => Pattern::Guard,
            AudioCue::AcornBolt => Pattern::Bolt,
            AudioCue::ThornMine => Pattern::Mine,
            AudioCue::PollenPulse => Pattern::Pulse,
            AudioCue::HazardHit => Pattern::Impact,
            AudioCue::Checkpoint => Pattern::Checkpoint,
            AudioCue::LapPassed => Pattern::Lap,
            AudioCue::RaceFinished => Pattern::Finish,
        };
        *next_seed = next_seed.wrapping_add(1);
        let handle = audio.add(SynthAudio::new(pattern, *next_seed));
        let route = MixRoute {
            music: false,
            base_gain: 0.48,
            current_gain: 0.48,
        };
        commands.spawn((
            AudioPlayer(handle),
            PlaybackSettings::DESPAWN.with_volume(Volume::Linear(route.base_gain)),
            route,
        ));
    }
}

fn update_mix(
    time: Res<Time>,
    settings: Res<AudioSettings>,
    frontend: Res<FrontEnd>,
    race: Res<RaceState>,
    mut audio: AudioMixQuery,
) {
    let dt = time.delta_secs().min(0.1);
    let (menu_target, race_target, results_target) = if race.finished {
        (0.0, 0.0, 0.24)
    } else if frontend.page == Page::Race {
        (0.0, 0.24, 0.0)
    } else if frontend.page == Page::Pause {
        (0.0, 0.14, 0.0)
    } else {
        (0.24, 0.0, 0.0)
    };

    for (mut route, mut playback, sink, music) in &mut audio {
        let scene_gain = if let Some(track) = music {
            match track.0 {
                Pattern::MenuMusic => menu_target,
                Pattern::RaceMusic => race_target,
                Pattern::ResultsMusic => results_target,
                _ => 0.0,
            }
        } else {
            1.0
        };
        let bus_gain = if route.music {
            settings.music_gain()
        } else {
            settings.sfx_gain()
        };
        let target = route.base_gain * scene_gain * bus_gain * settings.master_gain();
        let blend = 1.0 - (-dt * 5.5).exp();
        route.current_gain += (target - route.current_gain) * blend;
        let volume = Volume::Linear(route.current_gain);
        if let Some(mut sink) = sink {
            sink.set_volume(volume);
            if route.music && target <= 0.0001 && route.current_gain <= 0.0002 {
                sink.pause();
            } else if target > 0.0001 {
                sink.play();
            }
        } else {
            playback.volume = volume;
        }
    }
}

fn music_sample(pattern: Pattern, seconds: f32) -> f32 {
    let bpm = match pattern {
        Pattern::RaceMusic => 116.0,
        Pattern::ResultsMusic => 96.0,
        _ => 92.0,
    };
    let beat_seconds = 60.0 / bpm;
    let loop_seconds = beat_seconds * 16.0;
    let phase = seconds.rem_euclid(loop_seconds);
    let beat_position = phase / beat_seconds;
    let beat = beat_position.floor() as usize;
    let beat_phase = beat_position.fract();
    let bar = (beat / 4) % 4;
    let progression = if pattern == Pattern::ResultsMusic {
        [(60_i32, 4_i32), (57, 3), (53, 4), (55, 4)]
    } else {
        [(55_i32, 4_i32), (50, 3), (52, 3), (48, 4)]
    };
    let chord = progression[bar];
    let mut sample = 0.0;

    // Soft chord bed, held in eighth-note pulses instead of a static drone.
    let chord_pulse = 0.72 + 0.28 * (TAU * beat_phase).sin().max(0.0);
    for semitones in [0, chord.1, 7] {
        let hz = midi_hz(chord.0 + semitones + 12);
        sample += 0.022 * chord_pulse * (TAU * hz * seconds).sin();
    }

    // Rounded bass notes on every beat.
    let bass_hz = midi_hz(chord.0 - 12);
    let bass_envelope = (-beat_phase * 5.5).exp();
    sample += 0.14 * bass_envelope * (TAU * bass_hz * seconds).sin();
    sample += 0.035 * bass_envelope * (TAU * bass_hz * 2.01 * seconds).sin();

    // Bell-like arpeggio gives the repeated chord changes a clear melody.
    let eighth = (beat_position * 2.0).floor() as usize;
    let eighth_phase = (beat_position * 2.0).fract();
    let arp = [12, 19, 16, 19, 12, 16, 19, 16][eighth % 8];
    let melody_hz = midi_hz(chord.0 + arp);
    let pluck = (-eighth_phase * 7.5).exp();
    sample += 0.105 * pluck * sine_bell(melody_hz, seconds);

    // Gentle low kick and quiet noise taps anchor the rhythm without masking play.
    if beat.is_multiple_of(2) {
        let kick = (-beat_phase * 14.0).exp();
        let kick_hz = 50.0 + 38.0 * (-beat_phase * 9.0).exp();
        sample += 0.13 * kick * (TAU * kick_hz * beat_phase * beat_seconds).sin();
    }
    if beat_phase < 0.045 {
        let transient = deterministic_noise((beat as u32).wrapping_add(bar as u32 * 31));
        sample += 0.022 * (1.0 - beat_phase / 0.045) * transient;
    }

    // Blend the final 70 ms into the opening samples to hide the loop boundary.
    let crossfade_seconds = 0.07;
    let remaining = loop_seconds - phase;
    if remaining < crossfade_seconds {
        let weight = 1.0 - remaining / crossfade_seconds;
        let start = music_sample_unfaded(pattern, remaining);
        sample = sample * (1.0 - weight) + start * weight;
    }
    sample
}

fn music_sample_unfaded(pattern: Pattern, seconds: f32) -> f32 {
    // The wrapped call is safe: this helper deliberately omits the crossfade.
    let bpm = match pattern {
        Pattern::RaceMusic => 116.0,
        Pattern::ResultsMusic => 96.0,
        _ => 92.0,
    };
    let beat_seconds = 60.0 / bpm;
    let beat_position = seconds / beat_seconds;
    let beat = beat_position.floor() as usize;
    let bar = (beat / 4) % 4;
    let progression = if pattern == Pattern::ResultsMusic {
        [(60_i32, 4_i32), (57, 3), (53, 4), (55, 4)]
    } else {
        [(55_i32, 4_i32), (50, 3), (52, 3), (48, 4)]
    };
    let chord = progression[bar];
    let mut sample = 0.0;
    let beat_phase = beat_position.fract();
    let chord_pulse = 0.72 + 0.28 * (TAU * beat_phase).sin().max(0.0);
    for semitones in [0, chord.1, 7] {
        let hz = midi_hz(chord.0 + semitones + 12);
        sample += 0.022 * chord_pulse * (TAU * hz * seconds).sin();
    }
    let bass_hz = midi_hz(chord.0 - 12);
    let bass_envelope = (-beat_phase * 5.5).exp();
    sample += 0.14 * bass_envelope * (TAU * bass_hz * seconds).sin();
    sample += 0.035 * bass_envelope * (TAU * bass_hz * 2.01 * seconds).sin();
    let eighth = (beat_position * 2.0).floor() as usize;
    let eighth_phase = (beat_position * 2.0).fract();
    let arp = [12, 19, 16, 19, 12, 16, 19, 16][eighth % 8];
    sample += 0.105 * (-eighth_phase * 7.5).exp() * sine_bell(midi_hz(chord.0 + arp), seconds);
    if beat.is_multiple_of(2) {
        let kick = (-beat_phase * 14.0).exp();
        let kick_hz = 50.0 + 38.0 * (-beat_phase * 9.0).exp();
        sample += 0.13 * kick * (TAU * kick_hz * beat_phase * beat_seconds).sin();
    }
    if beat_phase < 0.045 {
        let transient = deterministic_noise((beat as u32).wrapping_add(bar as u32 * 31));
        sample += 0.022 * (1.0 - beat_phase / 0.045) * transient;
    }
    sample
}

fn cue_sample(pattern: Pattern, seconds: f32, seed: u32) -> f32 {
    let duration = pattern.duration().unwrap_or(0.1);
    let t = seconds / duration;
    let variation = 1.0 + ((seed % 7) as f32 - 3.0) * 0.006;
    let tail = (1.0 - t).clamp(0.0, 1.0);
    let noise = deterministic_noise((seconds * SAMPLE_RATE) as u32 ^ seed);
    match pattern {
        Pattern::MenuMove => 0.11 * tail.powf(2.5) * sine_bell(740.0 * variation, seconds),
        Pattern::Confirm => {
            let rising = 620.0 + 270.0 * t;
            0.19 * tail.powf(1.7) * sine_bell(rising * variation, seconds)
        }
        Pattern::Boost => {
            let sweep = 120.0 + 720.0 * t * t;
            let envelope = t.min(1.0 - t).max(0.0).sqrt();
            0.16 * envelope * (sine_bell(sweep * variation, seconds) + 0.20 * noise)
        }
        Pattern::Guard => {
            let envelope = (1.0 - t).powf(1.1);
            0.13 * envelope * ((TAU * 390.0 * seconds).sin() + 0.45 * (TAU * 585.0 * seconds).sin())
        }
        Pattern::Bolt => {
            let envelope = tail.powf(2.3);
            0.16 * envelope * sine_bell((650.0 - 360.0 * t) * variation, seconds)
        }
        Pattern::Mine => {
            let click = if t < 0.16 { 0.18 * noise } else { 0.0 };
            let body = 0.16 * tail.powf(1.4) * (TAU * (105.0 + 38.0 * t) * seconds).sin();
            click + body
        }
        Pattern::Pulse => {
            let swell = (std::f32::consts::PI * t).sin().max(0.0);
            0.15 * swell * (sine_bell(430.0, seconds) + 0.52 * sine_bell(645.0, seconds))
        }
        Pattern::Impact => {
            let body = 0.25 * (-seconds * 18.0).exp() * (TAU * (84.0 - 22.0 * t) * seconds).sin();
            let crunch = 0.09 * (-seconds * 24.0).exp() * noise;
            body + crunch
        }
        Pattern::Lap => {
            let note = if t < 0.42 { 587.33 } else { 783.99 };
            0.17 * tail.powf(1.25) * sine_bell(note * variation, seconds)
        }
        Pattern::Checkpoint => {
            let note = if t < 0.34 {
                660.0
            } else if t < 0.68 {
                830.0
            } else {
                990.0
            };
            let note_phase = (t * 3.0).fract();
            0.19 * (1.0 - note_phase).powf(0.8) * sine_bell(note * variation, seconds)
        }
        Pattern::Finish => {
            let chord = [523.25, 659.25, 783.99, 1046.5];
            let swell = (1.0 - t).powf(0.7);
            let body = chord
                .into_iter()
                .map(|frequency| sine_bell(frequency, seconds))
                .sum::<f32>();
            0.075 * swell * body
        }
        Pattern::MenuMusic | Pattern::RaceMusic | Pattern::ResultsMusic => 0.0,
    }
}

fn sine_bell(frequency: f32, seconds: f32) -> f32 {
    let fundamental = (TAU * frequency * seconds).sin();
    let overtone = (TAU * frequency * 2.0 * seconds).sin();
    let shimmer = (TAU * frequency * 3.01 * seconds).sin();
    fundamental * 0.72 + overtone * 0.20 + shimmer * 0.08
}

fn midi_hz(note: i32) -> f32 {
    440.0 * 2.0_f32.powf((note as f32 - 69.0) / 12.0)
}

fn deterministic_noise(value: u32) -> f32 {
    let mut bits = value.wrapping_mul(0x045d_9f3b).wrapping_add(0x27d4_eb2d);
    bits ^= bits >> 16;
    bits = bits.wrapping_mul(0x045d_9f3b);
    bits ^= bits >> 16;
    (bits as f32 / u32::MAX as f32) * 2.0 - 1.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixer_settings_clamp_and_mute() {
        let mut settings = AudioSettings::default();
        settings.set_master(1.5);
        settings.set_music(-0.5);
        settings.set_sfx(0.5);
        assert_eq!(settings.master, 1.0);
        assert_eq!(settings.music, 0.0);
        assert_eq!(settings.sfx_gain(), 0.25);
        settings.muted = true;
        assert_eq!(settings.master_gain(), 0.0);
    }

    #[test]
    fn synth_cues_are_finite_and_music_is_bounded() {
        for pattern in [
            Pattern::Confirm,
            Pattern::MenuMove,
            Pattern::Boost,
            Pattern::Guard,
            Pattern::Bolt,
            Pattern::Mine,
            Pattern::Pulse,
            Pattern::Impact,
            Pattern::Lap,
            Pattern::Checkpoint,
            Pattern::Finish,
        ] {
            let decoder = SynthDecoder::new(pattern, 7);
            let mut count = 0;
            for sample in decoder {
                assert!(sample.is_finite());
                assert!(sample.abs() <= 0.85);
                count += 1;
            }
            assert!(count > 1_000);
            assert!(count < 60_000);
        }

        for theme in [
            Pattern::MenuMusic,
            Pattern::RaceMusic,
            Pattern::ResultsMusic,
        ] {
            for frame in 0..10_000 {
                let sample = music_sample(theme, frame as f32 / SAMPLE_RATE);
                assert!(sample.is_finite());
                assert!(sample.abs() <= 0.85);
            }
        }
    }
}
