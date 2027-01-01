//! Pure-Rust real-time 48 kHz Web Audio DSP mixer and host sink bridge.
//!
//! Renders native `48,000 Hz` interleaved stereo `f32le` in fixed `20 ms`
//! (`960` frames = `1,920` `f32` samples) blocks matching `WEB-AUDIO-CONTRACT.md`.
//! Talks to the host exclusively via [`diting_runtime::audio_ring::WebAudioOutputHost`]
//! (R1/R2 clean, zero external audio crates) and spawns zero background threads
//! unless a host sink is attached AND a running context starts a source node.

use std::collections::{HashMap, HashSet};
use std::f64::consts::TAU;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::audio_ctx::{AudioParamTrack, BiquadFilterType, OscillatorType, ParamSlot};
use diting_runtime::audio_ring::{
    WEB_AUDIO_BLOCK_FRAMES, WEB_AUDIO_BLOCK_SAMPLES, WEB_AUDIO_CHANNELS, WEB_AUDIO_SAMPLE_RATE,
    WebAudioStreamSink, has_audio_output_host, open_audio_output_stream,
};

const HOST_SAMPLE_RATE: f64 = WEB_AUDIO_SAMPLE_RATE as f64;
const BLOCK_FRAMES: usize = WEB_AUDIO_BLOCK_FRAMES as usize;
const BLOCK_SAMPLES: usize = WEB_AUDIO_BLOCK_SAMPLES;
const BLOCK_DURATION: Duration = Duration::from_millis(20);
const DEPOP_FADE_FRAMES: usize = 32;
const STOP_FADE_FRAMES: usize = 16;
const IDLE_TAIL_BLOCKS: u32 = 5;

/// Unique node identifier within an [`AudioContextEngine`] graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct NodeId(pub(crate) u32);

impl NodeId {
    pub(crate) const DESTINATION: Self = Self(0);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContextState {
    Suspended,
    Running,
    Closed,
}

/// Immutable decoded `AudioBuffer` PCM snapshot for `AudioBufferSourceNode`.
#[derive(Clone, Debug)]
pub(crate) struct AudioBufferPcm {
    pub(crate) sample_rate: f64,
    pub(crate) channels: Vec<Vec<f32>>,
    pub(crate) length: usize,
}

// ---------------------------------------------------------------------------
// DSP Nodes
// ---------------------------------------------------------------------------

struct OscillatorState {
    wave_type: OscillatorType,
    frequency: AudioParamTrack,
    detune: AudioParamTrack,
    phase: f64,
    start_time: Option<f64>,
    stop_time: Option<f64>,
    finished: bool,
    stop_fade_rem: usize,
    last_sample: f32,
}

impl OscillatorState {
    fn new() -> Self {
        Self {
            wave_type: OscillatorType::Sine,
            frequency: AudioParamTrack::new(440.0, -24_000.0, 24_000.0),
            detune: AudioParamTrack::new(0.0, -153_600.0, 153_600.0),
            phase: 0.0,
            start_time: None,
            stop_time: None,
            finished: false,
            stop_fade_rem: 0,
            last_sample: 0.0,
        }
    }

    #[inline]
    fn sample_wave(wave: OscillatorType, phase: f64) -> f32 {
        match wave {
            OscillatorType::Sine => (phase * TAU).sin() as f32,
            OscillatorType::Triangle => {
                if phase < 0.25 {
                    (4.0 * phase) as f32
                } else if phase < 0.75 {
                    (2.0 - 4.0 * phase) as f32
                } else {
                    (4.0 * phase - 4.0) as f32
                }
            }
            OscillatorType::Square => {
                if phase < 0.5 {
                    1.0
                } else {
                    -1.0
                }
            }
            OscillatorType::Sawtooth => {
                if phase < 0.5 {
                    (2.0 * phase) as f32
                } else {
                    (2.0 * phase - 2.0) as f32
                }
            }
        }
    }

    fn render(&mut self, block_start_t: f64, out: &mut [f32; BLOCK_SAMPLES]) {
        out.fill(0.0);
        let Some(start_t) = self.start_time else {
            return;
        };
        if self.finished {
            return;
        }
        let dt = 1.0 / HOST_SAMPLE_RATE;
        let block_end_t = block_start_t + (BLOCK_FRAMES as f64) * dt;
        if start_t >= block_end_t {
            return;
        }
        let const_params = self.frequency.is_constant() && self.detune.is_constant();
        let const_freq = if const_params {
            let f = self.frequency.eval_at(block_start_t);
            let d = self.detune.eval_at(block_start_t);
            if d == 0.0 {
                f
            } else {
                f * 2.0_f64.powf(d / 1200.0)
            }
        } else {
            0.0
        };

        for frame in 0..BLOCK_FRAMES {
            let t = block_start_t + (frame as f64) * dt;
            if t < start_t {
                continue;
            }
            if let Some(stop_t) = self.stop_time
                && t >= stop_t
            {
                if self.stop_fade_rem == 0 {
                    if self.last_sample.abs() > 1e-4 {
                        self.stop_fade_rem = STOP_FADE_FRAMES;
                    } else {
                        self.finished = true;
                        break;
                    }
                }
                let s = self.last_sample * (self.stop_fade_rem as f32) / (STOP_FADE_FRAMES as f32);
                out[frame * 2] = s;
                out[frame * 2 + 1] = s;
                self.stop_fade_rem -= 1;
                if self.stop_fade_rem == 0 {
                    self.last_sample = 0.0;
                    self.finished = true;
                    break;
                }
                continue;
            }
            let freq = if const_params {
                const_freq
            } else {
                let f = self.frequency.eval_at(t);
                let d = self.detune.eval_at(t);
                if d == 0.0 {
                    f
                } else {
                    f * 2.0_f64.powf(d / 1200.0)
                }
            };
            let s = Self::sample_wave(self.wave_type, self.phase);
            out[frame * 2] = s;
            out[frame * 2 + 1] = s;
            self.last_sample = s;
            self.phase = (self.phase + freq * dt).rem_euclid(1.0);
        }
        self.frequency.prune_before(block_end_t);
        self.detune.prune_before(block_end_t);
    }
}

struct BufferSourceState {
    buffer: Option<Arc<AudioBufferPcm>>,
    playback_rate: AudioParamTrack,
    detune: AudioParamTrack,
    looping: bool,
    loop_start: f64,
    loop_end: f64,
    start_time: Option<f64>,
    stop_time: Option<f64>,
    play_pos: f64,
    max_duration: Option<f64>,
    elapsed_active: f64,
    finished: bool,
}

impl BufferSourceState {
    fn new() -> Self {
        Self {
            buffer: None,
            playback_rate: AudioParamTrack::new(1.0, 0.0, 1024.0),
            detune: AudioParamTrack::new(0.0, -153_600.0, 153_600.0),
            looping: false,
            loop_start: 0.0,
            loop_end: 0.0,
            start_time: None,
            stop_time: None,
            play_pos: 0.0,
            max_duration: None,
            elapsed_active: 0.0,
            finished: false,
        }
    }

    fn render(&mut self, block_start_t: f64, out: &mut [f32; BLOCK_SAMPLES]) {
        out.fill(0.0);
        let Some(start_t) = self.start_time else {
            return;
        };
        if self.finished {
            return;
        }
        let Some(buf) = self
            .buffer
            .as_ref()
            .filter(|b| b.length > 0 && !b.channels.is_empty())
        else {
            self.finished = true;
            return;
        };
        let dt = 1.0 / HOST_SAMPLE_RATE;
        let block_end_t = block_start_t + (BLOCK_FRAMES as f64) * dt;
        if start_t >= block_end_t {
            return;
        }
        let buf_len = buf.length as f64;
        let buf_sr = if buf.sample_rate > 0.0 {
            buf.sample_rate
        } else {
            HOST_SAMPLE_RATE
        };
        let (loop_lo, loop_hi) = if self.looping {
            let ls = (self.loop_start.max(0.0) * buf_sr).min(buf_len);
            let le = if self.loop_end > self.loop_start {
                (self.loop_end * buf_sr).min(buf_len)
            } else {
                buf_len
            };
            if le > ls + 1.0 {
                (ls, le)
            } else {
                (0.0, buf_len)
            }
        } else {
            (0.0, buf_len)
        };
        let loop_span = (loop_hi - loop_lo).max(1.0);
        let ch0 = &buf.channels[0];
        let ch1 = if buf.channels.len() >= 2 {
            &buf.channels[1]
        } else {
            ch0
        };

        for frame in 0..BLOCK_FRAMES {
            let t = block_start_t + (frame as f64) * dt;
            if t < start_t {
                continue;
            }
            if self.stop_time.is_some_and(|st| t >= st)
                || self
                    .max_duration
                    .is_some_and(|dur| self.elapsed_active >= dur)
            {
                self.finished = true;
                break;
            }
            if self.play_pos >= buf_len || self.play_pos < 0.0 {
                if self.looping {
                    self.play_pos = loop_lo + (self.play_pos - loop_lo).rem_euclid(loop_span);
                } else {
                    self.finished = true;
                    break;
                }
            }
            let idx0 = (self.play_pos.floor() as usize).min(buf.length - 1);
            let idx1 = if idx0 + 1 < buf.length {
                idx0 + 1
            } else if self.looping {
                (loop_lo as usize).min(buf.length - 1)
            } else {
                idx0
            };
            let frac = (self.play_pos - self.play_pos.floor()) as f32;
            let (l0, r0) = (
                ch0.get(idx0).copied().unwrap_or(0.0),
                ch1.get(idx0).copied().unwrap_or(0.0),
            );
            let (l1, r1) = (
                ch0.get(idx1).copied().unwrap_or(l0),
                ch1.get(idx1).copied().unwrap_or(r0),
            );
            out[frame * 2] = l0 + (l1 - l0) * frac;
            out[frame * 2 + 1] = r0 + (r1 - r0) * frac;

            let rate = self.playback_rate.eval_at(t);
            let det = self.detune.eval_at(t);
            let eff_rate = if det == 0.0 {
                rate
            } else {
                rate * 2.0_f64.powf(det / 1200.0)
            };
            self.play_pos += (buf_sr / HOST_SAMPLE_RATE) * eff_rate.max(0.0);
            self.elapsed_active += dt;
            if self.looping && self.play_pos >= loop_hi {
                self.play_pos = loop_lo + (self.play_pos - loop_lo).rem_euclid(loop_span);
            }
        }
        self.playback_rate.prune_before(block_end_t);
        self.detune.prune_before(block_end_t);
    }
}

struct ConstantSourceState {
    offset: AudioParamTrack,
    start_time: Option<f64>,
    stop_time: Option<f64>,
    finished: bool,
}

impl ConstantSourceState {
    fn new(initial: f64) -> Self {
        Self {
            offset: AudioParamTrack::new(initial, -3.4e38, 3.4e38),
            start_time: None,
            stop_time: None,
            finished: false,
        }
    }

    fn render(&mut self, block_start_t: f64, out: &mut [f32; BLOCK_SAMPLES]) {
        out.fill(0.0);
        let Some(start_t) = self.start_time else {
            return;
        };
        if self.finished {
            return;
        }
        let dt = 1.0 / HOST_SAMPLE_RATE;
        let block_end_t = block_start_t + (BLOCK_FRAMES as f64) * dt;
        if start_t >= block_end_t {
            return;
        }
        for frame in 0..BLOCK_FRAMES {
            let t = block_start_t + (frame as f64) * dt;
            if t < start_t {
                continue;
            }
            if self.stop_time.is_some_and(|st| t >= st) {
                self.finished = true;
                break;
            }
            let v = self.offset.eval_at(t) as f32;
            out[frame * 2] = v;
            out[frame * 2 + 1] = v;
        }
        self.offset.prune_before(block_end_t);
    }
}

struct BiquadState {
    filter_type: BiquadFilterType,
    frequency: AudioParamTrack,
    q: AudioParamTrack,
    detune: AudioParamTrack,
    gain: AudioParamTrack,
    z1_l: f64,
    z2_l: f64,
    z1_r: f64,
    z2_r: f64,
}

impl BiquadState {
    fn new() -> Self {
        Self {
            filter_type: BiquadFilterType::Lowpass,
            frequency: AudioParamTrack::new(350.0, 0.0, 24_000.0),
            q: AudioParamTrack::new(1.0, -3.4e38, 3.4e38),
            detune: AudioParamTrack::new(0.0, -153_600.0, 153_600.0),
            gain: AudioParamTrack::new(0.0, -40.0, 40.0),
            z1_l: 0.0,
            z2_l: 0.0,
            z1_r: 0.0,
            z2_r: 0.0,
        }
    }

    fn compute_coeffs(&self, t: f64) -> (f64, f64, f64, f64, f64) {
        let f_raw = self.frequency.eval_at(t);
        let det = self.detune.eval_at(t);
        let f0 = (if det == 0.0 {
            f_raw
        } else {
            f_raw * 2.0_f64.powf(det / 1200.0)
        })
        .clamp(10.0, 0.49 * HOST_SAMPLE_RATE);
        let w0 = TAU * f0 / HOST_SAMPLE_RATE;
        let (sin_w0, cos_w0) = w0.sin_cos();
        let q_raw = self.q.eval_at(t);
        let a = 10.0_f64.powf(self.gain.eval_at(t) / 40.0);
        let alpha_lin = sin_w0 / (2.0 * q_raw.clamp(1e-4, 1000.0));
        let alpha_db = sin_w0 / (2.0 * 10.0_f64.powf(q_raw.clamp(-40.0, 40.0) / 20.0).max(1e-4));
        let two_sqrt = 2.0 * a.sqrt() * (sin_w0 * std::f64::consts::FRAC_1_SQRT_2);

        let (b0, b1, b2, a0, a1, a2) = match self.filter_type {
            BiquadFilterType::Lowpass => (
                (1.0 - cos_w0) * 0.5,
                1.0 - cos_w0,
                (1.0 - cos_w0) * 0.5,
                1.0 + alpha_db,
                -2.0 * cos_w0,
                1.0 - alpha_db,
            ),
            BiquadFilterType::Highpass => (
                (1.0 + cos_w0) * 0.5,
                -(1.0 + cos_w0),
                (1.0 + cos_w0) * 0.5,
                1.0 + alpha_db,
                -2.0 * cos_w0,
                1.0 - alpha_db,
            ),
            BiquadFilterType::Bandpass => (
                alpha_lin,
                0.0,
                -alpha_lin,
                1.0 + alpha_lin,
                -2.0 * cos_w0,
                1.0 - alpha_lin,
            ),
            BiquadFilterType::Notch => (
                1.0,
                -2.0 * cos_w0,
                1.0,
                1.0 + alpha_lin,
                -2.0 * cos_w0,
                1.0 - alpha_lin,
            ),
            BiquadFilterType::Allpass => (
                1.0 - alpha_lin,
                -2.0 * cos_w0,
                1.0 + alpha_lin,
                1.0 + alpha_lin,
                -2.0 * cos_w0,
                1.0 - alpha_lin,
            ),
            BiquadFilterType::Peaking => (
                1.0 + alpha_lin * a,
                -2.0 * cos_w0,
                1.0 - alpha_lin * a,
                1.0 + alpha_lin / a,
                -2.0 * cos_w0,
                1.0 - alpha_lin / a,
            ),
            BiquadFilterType::Lowshelf => (
                a * ((a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt),
                2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0),
                a * ((a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt),
                (a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt,
                -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0),
                (a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt,
            ),
            BiquadFilterType::Highshelf => (
                a * ((a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0),
                a * ((a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt),
                (a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt,
                2.0 * ((a - 1.0) - (a + 1.0) * cos_w0),
                (a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt,
            ),
        };
        let inv = if a0.abs() > 1e-12 { 1.0 / a0 } else { 1.0 };
        (b0 * inv, b1 * inv, b2 * inv, a1 * inv, a2 * inv)
    }

    fn process_in_place(&mut self, block_start_t: f64, buf: &mut [f32; BLOCK_SAMPLES]) {
        let dt = 1.0 / HOST_SAMPLE_RATE;
        let const_params = self.frequency.is_constant()
            && self.q.is_constant()
            && self.detune.is_constant()
            && self.gain.is_constant();
        let mut coeffs = self.compute_coeffs(block_start_t);
        for frame in 0..BLOCK_FRAMES {
            if !const_params && (frame & 31) == 0 && frame > 0 {
                coeffs = self.compute_coeffs(block_start_t + (frame as f64) * dt);
            }
            let (b0, b1, b2, a1, a2) = coeffs;
            let xl = buf[frame * 2] as f64;
            let yl = b0 * xl + self.z1_l;
            self.z1_l = b1 * xl - a1 * yl + self.z2_l;
            self.z2_l = b2 * xl - a2 * yl;
            buf[frame * 2] = yl as f32;

            let xr = buf[frame * 2 + 1] as f64;
            let yr = b0 * xr + self.z1_r;
            self.z1_r = b1 * xr - a1 * yr + self.z2_r;
            self.z2_r = b2 * xr - a2 * yr;
            buf[frame * 2 + 1] = yr as f32;
        }
        for z in [
            &mut self.z1_l,
            &mut self.z2_l,
            &mut self.z1_r,
            &mut self.z2_r,
        ] {
            if z.abs() < 1e-25 {
                *z = 0.0;
            }
        }
        let end_t = block_start_t + (BLOCK_FRAMES as f64) * dt;
        self.frequency.prune_before(end_t);
        self.q.prune_before(end_t);
        self.detune.prune_before(end_t);
        self.gain.prune_before(end_t);
    }
}

struct CompressorState {
    threshold: AudioParamTrack,
    knee: AudioParamTrack,
    ratio: AudioParamTrack,
    attack: AudioParamTrack,
    release: AudioParamTrack,
    envelope: f64,
}

impl CompressorState {
    fn new(threshold: f64, knee: f64, ratio: f64) -> Self {
        Self {
            threshold: AudioParamTrack::new(threshold, -100.0, 0.0),
            knee: AudioParamTrack::new(knee, 0.0, 40.0),
            ratio: AudioParamTrack::new(ratio, 1.0, 20.0),
            attack: AudioParamTrack::new(0.003, 0.0, 1.0),
            release: AudioParamTrack::new(0.25, 0.0, 1.0),
            envelope: 0.0,
        }
    }

    fn process_in_place(&mut self, block_start_t: f64, buf: &mut [f32; BLOCK_SAMPLES]) {
        let thr = self.threshold.eval_at(block_start_t);
        let knee = self.knee.eval_at(block_start_t).max(0.0);
        let ratio = self.ratio.eval_at(block_start_t).max(1.0);
        let atk_c =
            (-1.0 / (self.attack.eval_at(block_start_t).max(0.0005) * HOST_SAMPLE_RATE)).exp();
        let rel_c =
            (-1.0 / (self.release.eval_at(block_start_t).max(0.005) * HOST_SAMPLE_RATE)).exp();
        let half_knee = knee * 0.5;
        for frame in 0..BLOCK_FRAMES {
            let peak = (buf[frame * 2].abs().max(buf[frame * 2 + 1].abs())) as f64;
            let c = if peak > self.envelope { atk_c } else { rel_c };
            self.envelope = c * self.envelope + (1.0 - c) * peak;
            let over = 20.0 * self.envelope.max(1e-7).log10() - thr;
            let gr_db = if knee > 1e-4 && over > -half_knee && over < half_knee {
                let x = over + half_knee;
                (1.0 / ratio - 1.0) * (x * x) / (2.0 * knee)
            } else if over >= half_knee {
                (1.0 / ratio - 1.0) * over
            } else {
                0.0
            };
            if gr_db < -1e-4 {
                let g = 10.0_f64.powf(gr_db / 20.0) as f32;
                buf[frame * 2] *= g;
                buf[frame * 2 + 1] *= g;
            }
        }
    }
}

enum NodeKind {
    Destination,
    Oscillator(OscillatorState),
    BufferSource(BufferSourceState),
    ConstantSource(ConstantSourceState),
    Gain { gain: AudioParamTrack },
    BiquadFilter(BiquadState),
    DynamicsCompressor(CompressorState),
    StereoPanner { pan: AudioParamTrack },
    PassThrough,
}

struct GraphNode {
    kind: NodeKind,
    inputs: Vec<NodeId>,
    outputs: Vec<NodeId>,
}

impl GraphNode {
    fn new(kind: NodeKind) -> Self {
        Self {
            kind,
            inputs: Vec::new(),
            outputs: Vec::new(),
        }
    }

    fn param_mut(&mut self, slot: ParamSlot) -> Option<&mut AudioParamTrack> {
        match (&mut self.kind, slot) {
            (NodeKind::Gain { gain }, ParamSlot::Gain) => Some(gain),
            (NodeKind::Oscillator(s), ParamSlot::Frequency) => Some(&mut s.frequency),
            (NodeKind::Oscillator(s), ParamSlot::Detune) => Some(&mut s.detune),
            (NodeKind::BufferSource(s), ParamSlot::PlaybackRate) => Some(&mut s.playback_rate),
            (NodeKind::BufferSource(s), ParamSlot::Detune) => Some(&mut s.detune),
            (NodeKind::ConstantSource(s), ParamSlot::Offset) => Some(&mut s.offset),
            (NodeKind::BiquadFilter(s), ParamSlot::Frequency) => Some(&mut s.frequency),
            (NodeKind::BiquadFilter(s), ParamSlot::Q) => Some(&mut s.q),
            (NodeKind::BiquadFilter(s), ParamSlot::Detune) => Some(&mut s.detune),
            (NodeKind::BiquadFilter(s), ParamSlot::Gain) => Some(&mut s.gain),
            (NodeKind::DynamicsCompressor(s), ParamSlot::Threshold) => Some(&mut s.threshold),
            (NodeKind::DynamicsCompressor(s), ParamSlot::Knee) => Some(&mut s.knee),
            (NodeKind::DynamicsCompressor(s), ParamSlot::Ratio) => Some(&mut s.ratio),
            (NodeKind::DynamicsCompressor(s), ParamSlot::Attack) => Some(&mut s.attack),
            (NodeKind::DynamicsCompressor(s), ParamSlot::Release) => Some(&mut s.release),
            (NodeKind::StereoPanner { pan }, ParamSlot::Pan) => Some(pan),
            _ => None,
        }
    }

    fn active_start_time(&self) -> Option<f64> {
        match &self.kind {
            NodeKind::Oscillator(s) if !s.finished => s.start_time,
            NodeKind::BufferSource(s) if !s.finished => s.start_time,
            NodeKind::ConstantSource(s) if !s.finished => s.start_time,
            _ => None,
        }
    }

    fn is_finished_source(&self) -> bool {
        match &self.kind {
            NodeKind::Oscillator(s) => s.finished,
            NodeKind::BufferSource(s) => s.finished,
            NodeKind::ConstantSource(s) => s.finished,
            _ => false,
        }
    }
}

/// C1-continuous soft limiter keeping normal audio (`|x| <= 0.85`) linear
/// while compressing peaks smoothly strictly inside `[-1.0, 1.0]`.
#[inline]
fn soft_limit(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    let a = x.abs();
    if a <= 0.85 {
        x
    } else {
        x.signum() * (0.85 + 0.15 * ((a - 0.85) / 0.15).tanh())
    }
}

// ---------------------------------------------------------------------------
// AudioGraphState + Real-Time Worker Thread
// ---------------------------------------------------------------------------

struct AudioGraphState {
    state: ContextState,
    base_running_secs: f64,
    resume_instant: Option<Instant>,
    dsp_frames: u64,
    worker_spawned: bool,
    need_depop_fade: bool,
    last_out_l: f32,
    last_out_r: f32,
    next_node_id: u32,
    nodes: HashMap<NodeId, GraphNode>,
    scratch_pool: Vec<Box<[f32; BLOCK_SAMPLES]>>,
}

impl AudioGraphState {
    fn new() -> Self {
        let mut nodes = HashMap::new();
        nodes.insert(NodeId::DESTINATION, GraphNode::new(NodeKind::Destination));
        Self {
            state: ContextState::Suspended,
            base_running_secs: 0.0,
            resume_instant: None,
            dsp_frames: 0,
            worker_spawned: false,
            need_depop_fade: false,
            last_out_l: 0.0,
            last_out_r: 0.0,
            next_node_id: 1,
            nodes,
            scratch_pool: Vec::new(),
        }
    }

    fn wall_running_secs(&self) -> f64 {
        match self.resume_instant {
            Some(t0) => self.base_running_secs + t0.elapsed().as_secs_f64(),
            None => self.base_running_secs,
        }
    }

    fn current_time(&self) -> f64 {
        self.wall_running_secs()
            .max((self.dsp_frames as f64) / HOST_SAMPLE_RATE)
    }

    fn alloc_node(&mut self, kind: NodeKind) -> NodeId {
        let id = NodeId(self.next_node_id);
        self.next_node_id = self.next_node_id.saturating_add(1).max(1);
        self.nodes.insert(id, GraphNode::new(kind));
        id
    }

    fn connect(&mut self, src: NodeId, dst: NodeId) {
        if src == dst || !self.nodes.contains_key(&src) || !self.nodes.contains_key(&dst) {
            return;
        }
        if let Some(sn) = self.nodes.get_mut(&src)
            && !sn.outputs.contains(&dst)
        {
            sn.outputs.push(dst);
        }
        if let Some(dn) = self.nodes.get_mut(&dst)
            && !dn.inputs.contains(&src)
        {
            dn.inputs.push(src);
        }
    }

    fn disconnect(&mut self, src: NodeId, dst_opt: Option<NodeId>) {
        match dst_opt {
            Some(dst) => {
                if let Some(sn) = self.nodes.get_mut(&src) {
                    sn.outputs.retain(|&id| id != dst);
                }
                if let Some(dn) = self.nodes.get_mut(&dst) {
                    dn.inputs.retain(|&id| id != src);
                }
            }
            None => {
                let Some(outs) = self
                    .nodes
                    .get_mut(&src)
                    .map(|n| std::mem::take(&mut n.outputs))
                else {
                    return;
                };
                for dst in outs {
                    if let Some(dn) = self.nodes.get_mut(&dst) {
                        dn.inputs.retain(|&id| id != src);
                    }
                }
            }
        }
    }

    fn remove_node(&mut self, id: NodeId) {
        if id == NodeId::DESTINATION {
            return;
        }
        self.disconnect(id, None);
        if let Some(ins) = self
            .nodes
            .get_mut(&id)
            .map(|n| std::mem::take(&mut n.inputs))
        {
            for src in ins {
                if let Some(sn) = self.nodes.get_mut(&src) {
                    sn.outputs.retain(|&o| o != id);
                }
            }
        }
        self.nodes.remove(&id);
    }

    fn has_active_sources(&self) -> bool {
        self.nodes.values().any(|n| n.active_start_time().is_some())
    }

    fn earliest_active_start(&self) -> Option<f64> {
        self.nodes
            .values()
            .filter_map(GraphNode::active_start_time)
            .filter(|&t| t > 0.0)
            .reduce(f64::min)
    }

    fn collect_render_order(&self) -> Vec<NodeId> {
        let mut order = Vec::new();
        let mut visited = HashSet::new();
        let mut visiting = HashSet::new();
        fn dfs(
            id: NodeId,
            nodes: &HashMap<NodeId, GraphNode>,
            visited: &mut HashSet<NodeId>,
            visiting: &mut HashSet<NodeId>,
            order: &mut Vec<NodeId>,
        ) {
            if visited.contains(&id) || visiting.contains(&id) {
                return;
            }
            let Some(node) = nodes.get(&id) else { return };
            visiting.insert(id);
            for &inp in &node.inputs {
                dfs(inp, nodes, visited, visiting, order);
            }
            visiting.remove(&id);
            visited.insert(id);
            order.push(id);
        }
        dfs(
            NodeId::DESTINATION,
            &self.nodes,
            &mut visited,
            &mut visiting,
            &mut order,
        );
        order
    }

    fn render_block(&mut self, out: &mut [f32; BLOCK_SAMPLES]) -> bool {
        let block_start_t = (self.dsp_frames as f64) / HOST_SAMPLE_RATE;
        if !self.has_active_sources() {
            out.fill(0.0);
            self.dsp_frames = self.dsp_frames.saturating_add(BLOCK_FRAMES as u64);
            self.last_out_l = 0.0;
            self.last_out_r = 0.0;
            return false;
        }
        let order = self.collect_render_order();
        let mut rendered: HashMap<NodeId, Box<[f32; BLOCK_SAMPLES]>> =
            HashMap::with_capacity(order.len());
        for id in order {
            let mut buf = self
                .scratch_pool
                .pop()
                .unwrap_or_else(|| Box::new([0.0f32; BLOCK_SAMPLES]));
            buf.fill(0.0);
            if let Some(node) = self.nodes.get(&id) {
                for &inp_id in &node.inputs {
                    if let Some(in_buf) = rendered.get(&inp_id) {
                        for (dst, &src) in buf.iter_mut().zip(in_buf.iter()) {
                            *dst += src;
                        }
                    }
                }
            }
            if let Some(node) = self.nodes.get_mut(&id) {
                match &mut node.kind {
                    NodeKind::Destination | NodeKind::PassThrough => {}
                    NodeKind::Oscillator(osc) => osc.render(block_start_t, &mut buf),
                    NodeKind::BufferSource(src) => src.render(block_start_t, &mut buf),
                    NodeKind::ConstantSource(cs) => cs.render(block_start_t, &mut buf),
                    NodeKind::Gain { gain } => {
                        if gain.is_constant() {
                            let g = gain.eval_at(block_start_t) as f32;
                            if g == 0.0 {
                                buf.fill(0.0);
                            } else if (g - 1.0).abs() > 1e-6 {
                                for s in buf.iter_mut() {
                                    *s *= g;
                                }
                            }
                        } else {
                            let dt = 1.0 / HOST_SAMPLE_RATE;
                            for frame in 0..BLOCK_FRAMES {
                                let g = gain.eval_at(block_start_t + (frame as f64) * dt) as f32;
                                buf[frame * 2] *= g;
                                buf[frame * 2 + 1] *= g;
                            }
                            gain.prune_before(block_start_t + (BLOCK_FRAMES as f64) * dt);
                        }
                    }
                    NodeKind::BiquadFilter(bq) => bq.process_in_place(block_start_t, &mut buf),
                    NodeKind::DynamicsCompressor(comp) => {
                        comp.process_in_place(block_start_t, &mut buf)
                    }
                    NodeKind::StereoPanner { pan } => {
                        let x = (pan.eval_at(block_start_t).clamp(-1.0, 1.0) + 1.0) * 0.5;
                        let (gr, gl) = (x * std::f64::consts::FRAC_PI_2).sin_cos();
                        for frame in 0..BLOCK_FRAMES {
                            let mono = 0.5 * (buf[frame * 2] + buf[frame * 2 + 1]);
                            buf[frame * 2] = mono * (gl as f32);
                            buf[frame * 2 + 1] = mono * (gr as f32);
                        }
                    }
                }
            }
            rendered.insert(id, buf);
        }
        if let Some(dest_buf) = rendered.get(&NodeId::DESTINATION) {
            for (dst, &src) in out.iter_mut().zip(dest_buf.iter()) {
                *dst = soft_limit(src);
            }
        } else {
            out.fill(0.0);
        }
        for (_, buf) in rendered {
            if self.scratch_pool.len() < 32 {
                self.scratch_pool.push(buf);
            }
        }
        self.last_out_l = out[BLOCK_SAMPLES - 2];
        self.last_out_r = out[BLOCK_SAMPLES - 1];
        self.dsp_frames = self.dsp_frames.saturating_add(BLOCK_FRAMES as u64);
        let finished: Vec<NodeId> = self
            .nodes
            .iter()
            .filter_map(|(&id, n)| n.is_finished_source().then_some(id))
            .collect();
        for id in finished {
            self.remove_node(id);
        }
        true
    }
}

struct EngineShared {
    inner: Mutex<AudioGraphState>,
    wake: Condvar,
    closed: AtomicBool,
}

/// Thread-safe handle to one live `AudioContext`'s DSP graph and lazy worker thread.
pub(crate) struct AudioContextEngine {
    shared: Arc<EngineShared>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl AudioContextEngine {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            shared: Arc::new(EngineShared {
                inner: Mutex::new(AudioGraphState::new()),
                wake: Condvar::new(),
                closed: AtomicBool::new(false),
            }),
            worker: Mutex::new(None),
        })
    }

    pub(crate) fn current_time(&self) -> f64 {
        self.shared
            .inner
            .lock()
            .map(|g| g.current_time())
            .unwrap_or(0.0)
    }

    pub(crate) fn resume(&self) {
        let should_spawn = {
            let Ok(mut g) = self.shared.inner.lock() else {
                return;
            };
            if g.state == ContextState::Closed {
                return;
            }
            if g.state != ContextState::Running {
                g.state = ContextState::Running;
                g.resume_instant = Some(Instant::now());
                g.need_depop_fade = false;
            }
            if g.has_active_sources() && !g.worker_spawned && has_audio_output_host() {
                g.worker_spawned = true;
                true
            } else {
                false
            }
        };
        if should_spawn {
            self.spawn_worker_on_current_host();
        }
        self.shared.wake.notify_all();
    }

    pub(crate) fn suspend(&self) {
        if let Ok(mut g) = self.shared.inner.lock()
            && g.state == ContextState::Running
        {
            g.base_running_secs = g.current_time();
            g.resume_instant = None;
            g.state = ContextState::Suspended;
            g.need_depop_fade = true;
        }
        self.shared.wake.notify_all();
    }

    pub(crate) fn close(&self) {
        let already = self.shared.closed.swap(true, Ordering::AcqRel);
        if let Ok(mut g) = self.shared.inner.lock() {
            g.base_running_secs = g.current_time();
            g.resume_instant = None;
            g.state = ContextState::Closed;
            g.need_depop_fade = true;
        }
        self.shared.wake.notify_all();
        if !already
            && let Ok(mut w) = self.worker.lock()
            && let Some(handle) = w.take()
        {
            let _ = handle.join();
        }
    }

    pub(crate) fn create_node_for_ctor(&self, ctor_name: &str) -> NodeId {
        let kind = match ctor_name {
            "AudioDestinationNode" => return NodeId::DESTINATION,
            "OscillatorNode" => NodeKind::Oscillator(OscillatorState::new()),
            "GainNode" => NodeKind::Gain {
                gain: AudioParamTrack::new(1.0, -3.4e38, 3.4e38),
            },
            "AudioBufferSourceNode" => NodeKind::BufferSource(BufferSourceState::new()),
            "ConstantSourceNode" => NodeKind::ConstantSource(ConstantSourceState::new(1.0)),
            "BiquadFilterNode" => NodeKind::BiquadFilter(BiquadState::new()),
            "DynamicsCompressorNode" => {
                NodeKind::DynamicsCompressor(CompressorState::new(-24.0, 30.0, 12.0))
            }
            "StereoPannerNode" => NodeKind::StereoPanner {
                pan: AudioParamTrack::new(0.0, -1.0, 1.0),
            },
            _ => NodeKind::PassThrough,
        };
        self.shared
            .inner
            .lock()
            .map(|mut g| g.alloc_node(kind))
            .unwrap_or(NodeId::DESTINATION)
    }

    pub(crate) fn connect(&self, src: NodeId, dst: NodeId) {
        if let Ok(mut g) = self.shared.inner.lock() {
            g.connect(src, dst);
        }
    }

    pub(crate) fn disconnect(&self, src: NodeId, dst: Option<NodeId>) {
        if let Ok(mut g) = self.shared.inner.lock() {
            g.disconnect(src, dst);
        }
    }

    pub(crate) fn prune_dead_node(&self, id: NodeId) {
        if let Ok(mut g) = self.shared.inner.lock()
            && g.nodes
                .get(&id)
                .is_some_and(|n| n.active_start_time().is_none() && n.inputs.is_empty())
        {
            g.remove_node(id);
        }
    }

    pub(crate) fn set_oscillator_type(&self, id: NodeId, ty: OscillatorType) {
        if let Ok(mut g) = self.shared.inner.lock()
            && let Some(n) = g.nodes.get_mut(&id)
            && let NodeKind::Oscillator(ref mut osc) = n.kind
        {
            osc.wave_type = ty;
        }
    }

    pub(crate) fn set_biquad_type(&self, id: NodeId, ty: BiquadFilterType) {
        if let Ok(mut g) = self.shared.inner.lock()
            && let Some(n) = g.nodes.get_mut(&id)
            && let NodeKind::BiquadFilter(ref mut bq) = n.kind
        {
            bq.filter_type = ty;
        }
    }

    pub(crate) fn set_buffer_source_buffer(&self, id: NodeId, pcm: Option<Arc<AudioBufferPcm>>) {
        if let Ok(mut g) = self.shared.inner.lock()
            && let Some(n) = g.nodes.get_mut(&id)
            && let NodeKind::BufferSource(ref mut src) = n.kind
        {
            src.buffer = pcm;
        }
    }

    pub(crate) fn set_buffer_source_loop(
        &self,
        id: NodeId,
        looping: Option<bool>,
        loop_start: Option<f64>,
        loop_end: Option<f64>,
    ) {
        if let Ok(mut g) = self.shared.inner.lock()
            && let Some(n) = g.nodes.get_mut(&id)
            && let NodeKind::BufferSource(ref mut src) = n.kind
        {
            if let Some(l) = looping {
                src.looping = l;
            }
            if let Some(ls) = loop_start.filter(|x| x.is_finite()) {
                src.loop_start = ls.max(0.0);
            }
            if let Some(le) = loop_end.filter(|x| x.is_finite()) {
                src.loop_end = le.max(0.0);
            }
        }
    }

    pub(crate) fn get_param_value(&self, id: NodeId, slot: ParamSlot) -> Option<f64> {
        let mut g = self.shared.inner.lock().ok()?;
        let t = g.current_time();
        g.nodes.get_mut(&id)?.param_mut(slot).map(|p| p.eval_at(t))
    }

    pub(crate) fn with_param_mut<R>(
        &self,
        id: NodeId,
        slot: ParamSlot,
        f: impl FnOnce(&mut AudioParamTrack, f64) -> R,
    ) -> Option<R> {
        let mut g = self.shared.inner.lock().ok()?;
        let now = g.current_time();
        let p = g.nodes.get_mut(&id)?.param_mut(slot)?;
        Some(f(p, now))
    }

    pub(crate) fn start_source(
        &self,
        id: NodeId,
        when: f64,
        offset: Option<f64>,
        duration: Option<f64>,
    ) {
        let should_spawn = {
            let Ok(mut g) = self.shared.inner.lock() else {
                return;
            };
            if g.state == ContextState::Closed {
                return;
            }
            // `when <= 0.0` means immediate start (render from the very first sample).
            let eff_when = if when.is_finite() && when > 0.0 {
                when
            } else {
                0.0
            };
            if let Some(n) = g.nodes.get_mut(&id) {
                match &mut n.kind {
                    NodeKind::Oscillator(osc) if osc.start_time.is_none() => {
                        osc.start_time = Some(eff_when);
                    }
                    NodeKind::ConstantSource(cs) if cs.start_time.is_none() => {
                        cs.start_time = Some(eff_when);
                    }
                    NodeKind::BufferSource(src) if src.start_time.is_none() => {
                        src.start_time = Some(eff_when);
                        let sr = src
                            .buffer
                            .as_ref()
                            .map(|b| b.sample_rate)
                            .filter(|&r| r > 0.0)
                            .unwrap_or(HOST_SAMPLE_RATE);
                        if let Some(off) = offset.filter(|x| x.is_finite() && *x > 0.0) {
                            src.play_pos = off * sr;
                        }
                        if let Some(dur) = duration.filter(|x| x.is_finite() && *x >= 0.0) {
                            src.max_duration = Some(dur);
                        }
                    }
                    _ => {}
                }
            }
            if g.state == ContextState::Running && !g.worker_spawned && has_audio_output_host() {
                g.worker_spawned = true;
                true
            } else {
                false
            }
        };
        if should_spawn {
            self.spawn_worker_on_current_host();
        }
        self.shared.wake.notify_all();
    }

    pub(crate) fn stop_source(&self, id: NodeId, when: f64) {
        if let Ok(mut g) = self.shared.inner.lock() {
            let eff_when = if when.is_finite() && when > 0.0 {
                when
            } else {
                g.current_time()
            };
            if let Some(n) = g.nodes.get_mut(&id) {
                match &mut n.kind {
                    NodeKind::Oscillator(osc) => osc.stop_time = Some(eff_when),
                    NodeKind::ConstantSource(cs) => cs.stop_time = Some(eff_when),
                    NodeKind::BufferSource(src) => src.stop_time = Some(eff_when),
                    _ => {}
                }
            }
        }
        self.shared.wake.notify_all();
    }

    #[cfg(test)]
    pub(crate) fn render_block_sync(&self, out: &mut [f32; BLOCK_SAMPLES]) -> bool {
        self.shared
            .inner
            .lock()
            .map(|mut g| g.render_block(out))
            .unwrap_or(false)
    }

    #[cfg(test)]
    pub(crate) fn has_worker_thread(&self) -> bool {
        self.shared
            .inner
            .lock()
            .map(|g| g.worker_spawned)
            .unwrap_or(false)
    }

    fn spawn_worker_on_current_host(&self) {
        let Some(sink) = open_audio_output_stream(
            WEB_AUDIO_SAMPLE_RATE,
            WEB_AUDIO_CHANNELS,
            WEB_AUDIO_BLOCK_FRAMES,
        ) else {
            if let Ok(mut g) = self.shared.inner.lock() {
                g.worker_spawned = false;
            }
            return;
        };
        let shared = Arc::clone(&self.shared);
        match std::thread::Builder::new()
            .name("diting-webaudio-dsp".to_string())
            .spawn(move || run_dsp_worker(shared, sink))
        {
            Ok(handle) => {
                if let Ok(mut slot) = self.worker.lock()
                    && let Some(prev) = slot.replace(handle)
                {
                    let _ = prev.join();
                }
            }
            Err(_) => {
                if let Ok(mut g) = self.shared.inner.lock() {
                    g.worker_spawned = false;
                }
            }
        }
    }
}

impl Drop for AudioContextEngine {
    fn drop(&mut self) {
        self.close();
    }
}

fn run_dsp_worker(shared: Arc<EngineShared>, mut sink: Box<dyn WebAudioStreamSink>) {
    let mut block = [0.0f32; BLOCK_SAMPLES];
    let mut idle_blocks = 0u32;
    let mut next_deadline: Option<Instant> = None;

    loop {
        if shared.closed.load(Ordering::Acquire) {
            break;
        }
        let should_render = {
            let Ok(mut g) = shared.inner.lock() else {
                break;
            };
            loop {
                if shared.closed.load(Ordering::Acquire) || g.state == ContextState::Closed {
                    break false;
                }
                if g.state == ContextState::Suspended {
                    if g.need_depop_fade && (g.last_out_l.abs() > 1e-4 || g.last_out_r.abs() > 1e-4)
                    {
                        g.need_depop_fade = false;
                        emit_depop_fade(&mut block, g.last_out_l, g.last_out_r);
                        g.last_out_l = 0.0;
                        g.last_out_r = 0.0;
                        drop(g);
                        let _ = sink.push_block(&block);
                        next_deadline = None;
                        break false;
                    }
                    next_deadline = None;
                    idle_blocks = 0;
                    g = match shared.wake.wait(g) {
                        Ok(guard) => guard,
                        Err(_) => break false,
                    };
                    continue;
                }
                if g.has_active_sources() {
                    idle_blocks = 0;
                    if next_deadline.is_none() {
                        let wall_f = (g.wall_running_secs() * HOST_SAMPLE_RATE).floor() as u64;
                        let target_f = g
                            .earliest_active_start()
                            .map(|t| (t * HOST_SAMPLE_RATE).floor() as u64)
                            .map(|sf| sf.clamp(wall_f.saturating_sub(BLOCK_FRAMES as u64), wall_f))
                            .unwrap_or(wall_f);
                        if target_f > g.dsp_frames {
                            g.dsp_frames = target_f;
                        }
                        next_deadline = Some(Instant::now());
                    }
                    break true;
                }
                if idle_blocks < IDLE_TAIL_BLOCKS && next_deadline.is_some() {
                    idle_blocks += 1;
                    break true;
                }
                next_deadline = None;
                idle_blocks = 0;
                g = match shared.wake.wait(g) {
                    Ok(guard) => guard,
                    Err(_) => break false,
                };
            }
        };

        if shared.closed.load(Ordering::Acquire) {
            break;
        }
        if !should_render {
            continue;
        }
        let rendered_ok = match shared.inner.lock() {
            Ok(mut g) if g.state == ContextState::Running => {
                g.render_block(&mut block);
                true
            }
            Ok(_) => false,
            Err(_) => break,
        };
        if !rendered_ok {
            continue;
        }
        if !sink.push_block(&block) {
            break;
        }
        if let Some(dl) = next_deadline {
            let next = dl + BLOCK_DURATION;
            let now = Instant::now();
            if next > now {
                if let Ok(g) = shared.inner.lock()
                    && !shared.closed.load(Ordering::Acquire)
                {
                    let _ = shared.wake.wait_timeout(g, next - now);
                }
                next_deadline = Some(next);
            } else {
                next_deadline = Some(now);
            }
        }
    }

    if let Ok(mut g) = shared.inner.lock()
        && (g.last_out_l.abs() > 1e-4 || g.last_out_r.abs() > 1e-4)
    {
        emit_depop_fade(&mut block, g.last_out_l, g.last_out_r);
        g.last_out_l = 0.0;
        g.last_out_r = 0.0;
        drop(g);
        let _ = sink.push_block(&block);
    }
    sink.close();
}

fn emit_depop_fade(block: &mut [f32; BLOCK_SAMPLES], start_l: f32, start_r: f32) {
    block.fill(0.0);
    for frame in 0..DEPOP_FADE_FRAMES {
        let gain = 1.0 - ((frame + 1) as f32) / (DEPOP_FADE_FRAMES as f32);
        block[frame * 2] = start_l * gain;
        block[frame * 2 + 1] = start_r * gain;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use diting_runtime::audio_ring::{ThreadAudioHostGuard, WebAudioOutputHost};
    use std::sync::atomic::AtomicU64;

    struct MockSink {
        blocks: Arc<Mutex<Vec<Vec<f32>>>>,
        closed_count: Arc<AtomicU64>,
    }

    impl WebAudioStreamSink for MockSink {
        fn push_block(&mut self, interleaved_f32: &[f32]) -> bool {
            if let Ok(mut b) = self.blocks.lock() {
                b.push(interleaved_f32.to_vec());
            }
            true
        }

        fn close(&mut self) {
            self.closed_count.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct MockHost {
        opened_params: Arc<Mutex<Vec<(u32, u16, u32)>>>,
        blocks: Arc<Mutex<Vec<Vec<f32>>>>,
        closed_count: Arc<AtomicU64>,
    }

    impl MockHost {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                opened_params: Arc::new(Mutex::new(Vec::new())),
                blocks: Arc::new(Mutex::new(Vec::new())),
                closed_count: Arc::new(AtomicU64::new(0)),
            })
        }
    }

    impl WebAudioOutputHost for MockHost {
        fn open(
            &self,
            sample_rate: u32,
            channels: u16,
            block_frames: u32,
        ) -> Option<Box<dyn WebAudioStreamSink>> {
            self.opened_params
                .lock()
                .unwrap()
                .push((sample_rate, channels, block_frames));
            Some(Box::new(MockSink {
                blocks: Arc::clone(&self.blocks),
                closed_count: Arc::clone(&self.closed_count),
            }))
        }
    }

    fn rms_left(samples: &[f32]) -> f64 {
        let n = samples.len() / 2;
        if n == 0 {
            return 0.0;
        }
        let sum_sq: f64 = samples
            .iter()
            .step_by(2)
            .map(|&s| (s as f64) * (s as f64))
            .sum();
        (sum_sq / (n as f64)).sqrt()
    }

    #[test]
    fn dsp_440hz_sine_gain_linear_ramp_frequency_and_stop_silence() {
        let eng = AudioContextEngine::new();
        let osc = eng.create_node_for_ctor("OscillatorNode");
        let gain = eng.create_node_for_ctor("GainNode");

        eng.with_param_mut(osc, ParamSlot::Frequency, |p, _| p.set_value(440.0));
        eng.with_param_mut(gain, ParamSlot::Gain, |p, now| {
            p.set_value(0.0);
            p.set_value_at_time(0.0, 0.0);
            p.linear_ramp_to_value_at_time(0.5, 0.100, now);
        });
        eng.connect(osc, gain);
        eng.connect(gain, NodeId::DESTINATION);

        eng.start_source(osc, 0.0, None, None);
        eng.stop_source(osc, 0.140);

        let mut blocks = Vec::new();
        for _ in 0..10 {
            let mut blk = [0.0f32; BLOCK_SAMPLES];
            eng.render_block_sync(&mut blk);
            blocks.push(blk);
        }

        let rms0 = rms_left(&blocks[0]);
        let rms2 = rms_left(&blocks[2]);
        let rms4 = rms_left(&blocks[4]);
        let rms5 = rms_left(&blocks[5]);
        assert!(rms0 > 0.01 && rms0 < rms2, "rms0={rms0} rms2={rms2}");
        assert!(rms2 < rms4, "rms2={rms2} rms4={rms4}");
        assert!(
            (rms5 - 0.35355).abs() < 0.01,
            "steady 0.5 sine RMS expected ~0.3536, got {rms5}"
        );

        let mut steady_left = Vec::with_capacity(BLOCK_FRAMES * 2);
        for blk in &blocks[5..7] {
            for f in 0..BLOCK_FRAMES {
                steady_left.push(blk[f * 2]);
            }
        }
        let mut crossings = 0usize;
        let mut first_idx = None;
        let mut last_idx = None;
        for i in 1..steady_left.len() {
            if steady_left[i - 1] <= 0.0 && steady_left[i] > 0.0 {
                if first_idx.is_none() {
                    first_idx = Some(i);
                }
                last_idx = Some(i);
                crossings += 1;
            }
        }
        assert!(
            crossings >= 15,
            "expected >=15 cycles in 40ms, got {crossings}"
        );
        let measured_hz = ((crossings - 1) as f64)
            / (((last_idx.unwrap() - first_idx.unwrap()) as f64) / HOST_SAMPLE_RATE);
        assert!(
            (measured_hz - 440.0).abs() < 3.0,
            "expected ~440 Hz, measured {measured_hz:.2} Hz"
        );

        for blk in &blocks {
            for f in 0..BLOCK_FRAMES {
                assert_eq!(blk[f * 2], blk[f * 2 + 1]);
                assert!(blk[f * 2].abs() <= 1.0);
            }
        }
        assert_eq!(rms_left(&blocks[8]), 0.0, "expected silence after stop()");
        assert_eq!(rms_left(&blocks[9]), 0.0, "expected silence after stop()");
    }

    #[test]
    fn dsp_moba_3d_sfx_chain_realtime_host_open_push_close() {
        let host = MockHost::new();
        let _guard = ThreadAudioHostGuard::enter(Arc::clone(&host) as Arc<dyn WebAudioOutputHost>);

        let eng = AudioContextEngine::new();
        assert!(!eng.has_worker_thread());
        assert!(host.opened_params.lock().unwrap().is_empty());

        let comp = eng.create_node_for_ctor("DynamicsCompressorNode");
        eng.with_param_mut(comp, ParamSlot::Threshold, |p, _| p.set_value(-14.0));
        eng.with_param_mut(comp, ParamSlot::Knee, |p, _| p.set_value(12.0));
        eng.with_param_mut(comp, ParamSlot::Ratio, |p, _| p.set_value(6.0));
        let master = eng.create_node_for_ctor("GainNode");
        eng.with_param_mut(master, ParamSlot::Gain, |p, _| p.set_value(0.8));
        eng.connect(master, comp);
        eng.connect(comp, NodeId::DESTINATION);

        eng.resume();
        let t0 = eng.current_time();
        let dur = 0.072;

        let osc = eng.create_node_for_ctor("OscillatorNode");
        eng.set_oscillator_type(osc, OscillatorType::Triangle);
        eng.with_param_mut(osc, ParamSlot::Frequency, |p, now| {
            p.set_value_at_time(420.0, t0);
            p.exponential_ramp_to_value_at_time(145.0, t0 + dur, now);
        });
        let env = eng.create_node_for_ctor("GainNode");
        eng.with_param_mut(env, ParamSlot::Gain, |p, now| {
            p.set_value(0.0001);
            p.set_value_at_time(0.0001, t0);
            p.linear_ramp_to_value_at_time(0.18, t0 + 0.008, now);
            p.exponential_ramp_to_value_at_time(0.0001, t0 + dur, now);
        });
        eng.connect(osc, env);
        eng.connect(env, master);
        eng.start_source(osc, t0, None, None);
        eng.stop_source(osc, t0 + dur + 0.012);

        assert!(eng.has_worker_thread());
        let wait_t0 = Instant::now();
        while host.blocks.lock().unwrap().len() < 3
            && wait_t0.elapsed() < Duration::from_millis(400)
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        eng.close();

        let opened = host.opened_params.lock().unwrap();
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0], (48_000, 2, 960));

        let blocks = host.blocks.lock().unwrap();
        assert!(
            blocks.len() >= 3,
            "expected >=3 pushed 20ms blocks, got {}",
            blocks.len()
        );
        let mut peak_abs = 0.0f32;
        for blk in blocks.iter() {
            assert_eq!(blk.len(), BLOCK_SAMPLES);
            for &s in blk {
                assert!(s.is_finite() && s.abs() <= 1.0, "out-of-bounds PCM {s}");
                peak_abs = peak_abs.max(s.abs());
            }
        }
        assert!(
            peak_abs > 0.05,
            "moba-3d sfx chain produced silent output: peak={peak_abs}"
        );
        assert_eq!(host.closed_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn dsp_buffer_source_resampling_and_biquad_lowpass_highpass_bandpass() {
        let sr = 44_100.0;
        let len = 4410;
        let ch0: Vec<f32> = (0..len)
            .map(|i| {
                let t = (i as f64) / sr;
                (((TAU * 200.0 * t).sin() + (TAU * 8000.0 * t).sin()) * 0.4) as f32
            })
            .collect();
        let mixed_pcm = Arc::new(AudioBufferPcm {
            sample_rate: sr,
            channels: vec![ch0],
            length: len,
        });

        let high_only = Arc::new(AudioBufferPcm {
            sample_rate: 48_000.0,
            channels: vec![
                (0..4800)
                    .map(|i| ((TAU * 8000.0 * (i as f64) / 48_000.0).sin() * 0.5) as f32)
                    .collect(),
            ],
            length: 4800,
        });
        let run_high = |ftype: BiquadFilterType, cutoff: f64| -> f64 {
            let eng = AudioContextEngine::new();
            let src = eng.create_node_for_ctor("AudioBufferSourceNode");
            eng.set_buffer_source_buffer(src, Some(Arc::clone(&high_only)));
            let bq = eng.create_node_for_ctor("BiquadFilterNode");
            eng.set_biquad_type(bq, ftype);
            eng.with_param_mut(bq, ParamSlot::Frequency, |p, _| p.set_value(cutoff));
            eng.connect(src, bq);
            eng.connect(bq, NodeId::DESTINATION);
            eng.start_source(src, 0.0, None, None);
            let mut blk = [0.0f32; BLOCK_SAMPLES];
            eng.render_block_sync(&mut blk);
            eng.render_block_sync(&mut blk);
            rms_left(&blk)
        };

        let lp_8k = run_high(BiquadFilterType::Lowpass, 500.0);
        let hp_8k = run_high(BiquadFilterType::Highpass, 500.0);
        let bp_8k_miss = run_high(BiquadFilterType::Bandpass, 500.0);
        let bp_8k_hit = run_high(BiquadFilterType::Bandpass, 8000.0);
        assert!(lp_8k < 0.01 && hp_8k > 0.30, "lp={lp_8k} hp={hp_8k}");
        assert!(
            bp_8k_miss < 0.03 && bp_8k_hit > 0.25,
            "bp_miss={bp_8k_miss} bp_hit={bp_8k_hit}"
        );

        let eng = AudioContextEngine::new();
        let src = eng.create_node_for_ctor("AudioBufferSourceNode");
        eng.set_buffer_source_buffer(src, Some(mixed_pcm));
        let bq = eng.create_node_for_ctor("BiquadFilterNode");
        eng.set_biquad_type(bq, BiquadFilterType::Lowpass);
        eng.with_param_mut(bq, ParamSlot::Frequency, |p, _| p.set_value(600.0));
        eng.connect(src, bq);
        eng.connect(bq, NodeId::DESTINATION);
        eng.start_source(src, 0.0, None, None);
        let mut blk = [0.0f32; BLOCK_SAMPLES];
        eng.render_block_sync(&mut blk);
        eng.render_block_sync(&mut blk);
        let rms = rms_left(&blk);
        assert!(
            rms > 0.20 && rms < 0.35,
            "44.1kHz resampled two-tone lowpass RMS={rms}"
        );
    }

    #[test]
    fn dsp_zero_overhead_without_host_and_constant_source_and_disconnect_and_drop() {
        assert!(!has_audio_output_host());
        let eng = AudioContextEngine::new();
        let cs = eng.create_node_for_ctor("ConstantSourceNode");
        eng.with_param_mut(cs, ParamSlot::Offset, |p, _| p.set_value(0.4));
        eng.connect(cs, NodeId::DESTINATION);
        eng.resume();
        eng.start_source(cs, 0.0, None, None);
        assert!(!eng.has_worker_thread());

        let mut blk = [0.0f32; BLOCK_SAMPLES];
        eng.render_block_sync(&mut blk);
        assert!((blk[0] - 0.4).abs() < 1e-5, "got blk[0]={}", blk[0]);
        assert!((blk[1] - 0.4).abs() < 1e-5, "got blk[1]={}", blk[1]);

        eng.disconnect(cs, None);
        eng.render_block_sync(&mut blk);
        assert_eq!(blk[0], 0.0);

        let host = MockHost::new();
        let _guard = ThreadAudioHostGuard::enter(Arc::clone(&host) as Arc<dyn WebAudioOutputHost>);
        {
            let eng2 = AudioContextEngine::new();
            let osc = eng2.create_node_for_ctor("OscillatorNode");
            eng2.connect(osc, NodeId::DESTINATION);
            eng2.resume();
            eng2.start_source(osc, 0.0, None, None);
            assert!(eng2.has_worker_thread());
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(host.closed_count.load(Ordering::SeqCst), 1);
    }
}
