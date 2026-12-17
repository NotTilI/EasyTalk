//! Audio: Mikrofon-Aufnahme, Mischen der Gesprächspartner, Wiedergabe und
//! synthetisch erzeugte Klingeltöne (keine Sound-Dateien nötig).
//!
//! Intern wird mit 16 kHz Mono gearbeitet. Ein Paket = 20 ms = 320 Samples,
//! komprimiert mit G.711 µ-law (8 Bit pro Sample, 16 kB/s).

use crate::identity::PeerId;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const RATE: u32 = 16_000;
pub const FRAME: usize = 320;

/// Puffergrenzen pro Gesprächspartner (in Samples bei 16 kHz).
const PREBUFFER: usize = 960; // 60 ms
const MAX_BUFFER: usize = 4_800; // 300 ms
const TRIM_TO: usize = 1_600; // 100 ms

// ---------------------------------------------------------------- µ-law

const ULAW_BIAS: i32 = 0x84;
const ULAW_CLIP: i32 = 32_635;

pub fn ulaw_encode(sample: i16) -> u8 {
    let mut s = sample as i32;
    let sign = if s < 0 {
        s = -s;
        0x80
    } else {
        0
    };
    if s > ULAW_CLIP {
        s = ULAW_CLIP;
    }
    s += ULAW_BIAS;
    let mut exponent = 7;
    let mut mask = 0x4000;
    while exponent > 0 && (s & mask) == 0 {
        exponent -= 1;
        mask >>= 1;
    }
    let mantissa = (s >> (exponent + 3)) & 0x0f;
    !((sign | (exponent << 4) | mantissa) as u8)
}

pub fn ulaw_decode(u: u8) -> i16 {
    let u = !u as i32;
    let sign = u & 0x80;
    let exponent = (u >> 4) & 0x07;
    let mantissa = u & 0x0f;
    let s = (((mantissa << 3) + ULAW_BIAS) << exponent) - ULAW_BIAS;
    (if sign != 0 { -s } else { s }) as i16
}

// ---------------------------------------------------------------- Mixer

struct PeerBuf {
    buf: VecDeque<f32>,
    primed: bool,
    level: f32,
    last: Instant,
}

#[derive(Default)]
struct Mixer {
    peers: HashMap<PeerId, PeerBuf>,
}

impl Mixer {
    fn next_sample(&mut self) -> f32 {
        let mut sum = 0.0;
        for p in self.peers.values_mut() {
            if !p.primed {
                continue;
            }
            match p.buf.pop_front() {
                Some(s) => sum += s,
                None => p.primed = false,
            }
        }
        // weiches Begrenzen statt hartem Clipping
        if sum.abs() > 0.9 {
            sum.signum() * (0.9 + (sum.abs() - 0.9).tanh() * 0.1)
        } else {
            sum
        }
    }
}

/// Wird zwischen Netzwerk, Audio-Thread und UI geteilt.
pub struct AudioShared {
    mixer: Mutex<Mixer>,
    pub muted: AtomicBool,
    pub deafened: AtomicBool,
    my_level: AtomicU32,
    my_level_at: Mutex<Instant>,
    pub error: Mutex<Option<String>>,
}

impl Default for AudioShared {
    fn default() -> Self {
        Self {
            mixer: Mutex::new(Mixer::default()),
            muted: AtomicBool::new(false),
            deafened: AtomicBool::new(false),
            my_level: AtomicU32::new(0),
            my_level_at: Mutex::new(Instant::now()),
            error: Mutex::new(None),
        }
    }
}

impl AudioShared {
    /// Empfangene Audiodaten eines Gesprächspartners einspeisen.
    pub fn push_remote(&self, peer: PeerId, data: &[u8]) {
        if data.len() > FRAME * 4 {
            return;
        }
        let samples: Vec<f32> = data.iter().map(|&b| ulaw_decode(b) as f32 / 32768.0).collect();
        let rms = rms(&samples);
        let mut mixer = self.mixer.lock();
        let p = mixer.peers.entry(peer).or_insert_with(|| PeerBuf {
            buf: VecDeque::with_capacity(MAX_BUFFER + FRAME),
            primed: false,
            level: 0.0,
            last: Instant::now(),
        });
        p.buf.extend(samples);
        if !p.primed && p.buf.len() >= PREBUFFER {
            p.primed = true;
        }
        if p.buf.len() > MAX_BUFFER {
            let drop = p.buf.len() - TRIM_TO;
            p.buf.drain(..drop);
        }
        p.level = rms;
        p.last = Instant::now();
    }

    pub fn remove_peer(&self, peer: &PeerId) {
        self.mixer.lock().peers.remove(peer);
    }

    pub fn clear(&self) {
        self.mixer.lock().peers.clear();
    }

    /// Spricht die Person gerade?
    pub fn is_speaking(&self, peer: &PeerId) -> bool {
        let mixer = self.mixer.lock();
        mixer
            .peers
            .get(peer)
            .map(|p| p.level > 0.02 && p.last.elapsed() < Duration::from_millis(300))
            .unwrap_or(false)
    }

    pub fn me_speaking(&self) -> bool {
        let level = f32::from_bits(self.my_level.load(Ordering::Relaxed));
        level > 0.02 && self.my_level_at.lock().elapsed() < Duration::from_millis(300)
    }

    fn set_my_level(&self, level: f32) {
        self.my_level.store(level.to_bits(), Ordering::Relaxed);
        *self.my_level_at.lock() = Instant::now();
    }
}

fn rms(s: &[f32]) -> f32 {
    if s.is_empty() {
        return 0.0;
    }
    (s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32).sqrt()
}

// ---------------------------------------------------------------- Töne

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tone {
    /// Eingehender Anruf
    Incoming,
    /// Ausgehender Anruf (Freizeichen)
    Outgoing,
    /// Kurzer Hinweis bei neuer Nachricht (einmalig)
    Message,
}

impl Tone {
    /// Erzeugt das Sample zum Zeitpunkt `t` (Sekunden).
    fn sample(self, t: f32) -> f32 {
        fn note(t: f32, start: f32, len: f32, freq: f32) -> f32 {
            let x = t - start;
            if x < 0.0 || x > len {
                return 0.0;
            }
            let attack = (x / 0.008).min(1.0);
            let decay = (-(x / len) * 3.0).exp();
            let s = (std::f32::consts::TAU * freq * x).sin() + 0.25 * (std::f32::consts::TAU * freq * 2.0 * x).sin();
            s * attack * decay
        }
        match self {
            Tone::Incoming => {
                let t = t % 2.2;
                0.22 * (note(t, 0.0, 0.18, 659.25)
                    + note(t, 0.15, 0.18, 783.99)
                    + note(t, 0.30, 0.35, 1046.50)
                    + note(t, 0.60, 0.18, 783.99)
                    + note(t, 0.75, 0.40, 1046.50))
            }
            Tone::Outgoing => {
                let t = t % 3.0;
                0.12 * (note(t, 0.0, 0.9, 523.25) + 0.6 * note(t, 0.0, 0.9, 659.25))
            }
            Tone::Message => 0.18 * (note(t, 0.0, 0.12, 1046.50) + note(t, 0.09, 0.2, 1318.51)),
        }
    }
}

// ---------------------------------------------------------------- Audio-Thread

pub enum AudioCmd {
    StartCall { input: Option<String>, output: Option<String> },
    StopCall,
    Tone(Option<Tone>, Option<String>),
    ListDevices(Sender<(Vec<String>, Vec<String>)>),
    Quit,
}

/// Wird mit jedem fertig kodierten 20-ms-Paket aufgerufen.
pub type FrameSink = Arc<dyn Fn(Vec<u8>) + Send + Sync>;

pub fn spawn_audio_thread(shared: Arc<AudioShared>, sink: FrameSink) -> Sender<AudioCmd> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("audio".into())
        .spawn(move || audio_thread(rx, shared, sink))
        .expect("audio thread");
    tx
}

fn audio_thread(rx: Receiver<AudioCmd>, shared: Arc<AudioShared>, sink: FrameSink) {
    let host = cpal::default_host();
    let mut _call_streams: Option<(cpal::Stream, cpal::Stream)> = None;
    let mut tone_stream: Option<(cpal::Stream, Tone, Instant)> = None;

    loop {
        let cmd = match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(c) => Some(c),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
            Err(_) => break,
        };
        // Einmalige Töne nach dem Abspielen wieder schließen.
        if let Some((_, Tone::Message, started)) = &tone_stream {
            if started.elapsed() > Duration::from_millis(600) {
                tone_stream = None;
            }
        }
        let Some(cmd) = cmd else { continue };
        match cmd {
            AudioCmd::StartCall { input, output } => {
                _call_streams = None;
                shared.clear();
                match start_call_streams(&host, &shared, &sink, input.as_deref(), output.as_deref()) {
                    Ok(s) => {
                        *shared.error.lock() = None;
                        _call_streams = Some(s);
                    }
                    Err(e) => {
                        *shared.error.lock() = Some(e);
                    }
                }
            }
            AudioCmd::StopCall => {
                _call_streams = None;
                shared.clear();
            }
            AudioCmd::Tone(tone, output) => {
                if let Some(tone) = tone {
                    if tone_stream.as_ref().map(|t| t.1) == Some(tone) && tone != Tone::Message {
                        continue;
                    }
                    tone_stream = None;
                    match open_output(&host, output.as_deref(), {
                        let mut t = 0.0f32;
                        let mut dt = 0.0f32;
                        move |buf: &mut [f32], rate: u32| {
                            if dt == 0.0 {
                                dt = 1.0 / rate as f32;
                            }
                            for s in buf.iter_mut() {
                                *s = tone.sample(t);
                                t += dt;
                            }
                        }
                    }) {
                        Ok(stream) => tone_stream = Some((stream, tone, Instant::now())),
                        Err(e) => eprintln!("Ton konnte nicht abgespielt werden: {e}"),
                    }
                } else {
                    tone_stream = None;
                }
            }
            AudioCmd::ListDevices(reply) => {
                let inputs = host
                    .input_devices()
                    .map(|it| it.filter_map(|d| d.name().ok()).collect())
                    .unwrap_or_default();
                let outputs = host
                    .output_devices()
                    .map(|it| it.filter_map(|d| d.name().ok()).collect())
                    .unwrap_or_default();
                let _ = reply.send((inputs, outputs));
            }
            AudioCmd::Quit => break,
        }
    }
}

fn find_device(host: &cpal::Host, name: Option<&str>, input: bool) -> Option<cpal::Device> {
    if let Some(name) = name {
        let devs = if input { host.input_devices().ok() } else { host.output_devices().ok() };
        if let Some(mut devs) = devs {
            if let Some(d) = devs.find(|d| d.name().map(|n| n == name).unwrap_or(false)) {
                return Some(d);
            }
        }
    }
    if input {
        host.default_input_device()
    } else {
        host.default_output_device()
    }
}

fn start_call_streams(
    host: &cpal::Host,
    shared: &Arc<AudioShared>,
    sink: &FrameSink,
    input: Option<&str>,
    output: Option<&str>,
) -> Result<(cpal::Stream, cpal::Stream), String> {
    // Wiedergabe: Mixer (16 kHz) -> Gerätesamplerate
    let out_shared = shared.clone();
    let mut prev = 0.0f32;
    let mut next = 0.0f32;
    let mut frac = 0.0f32;
    let mut pending: VecDeque<f32> = VecDeque::new();
    let out_stream = open_output(host, output, move |buf: &mut [f32], rate: u32| {
        let step = RATE as f32 / rate as f32;
        // benötigte Anzahl 16-kHz-Samples berechnen und unter einem Lock holen;
        // Überschuss bleibt für den nächsten Callback in `pending`.
        let needed = (buf.len() as f32 * step + frac).ceil() as usize + 1;
        if pending.len() < needed {
            let mut mixer = out_shared.mixer.lock();
            while pending.len() < needed {
                pending.push_back(mixer.next_sample());
            }
        }
        let deaf = out_shared.deafened.load(Ordering::Relaxed);
        for s in buf.iter_mut() {
            while frac >= 1.0 {
                prev = next;
                next = pending.pop_front().unwrap_or(0.0);
                frac -= 1.0;
            }
            *s = if deaf { 0.0 } else { prev + (next - prev) * frac };
            frac += step;
        }
    })?;

    // Aufnahme: Gerät -> 16 kHz Mono -> 20-ms-Pakete
    let device = find_device(host, input, true).ok_or_else(|| crate::tr!("Kein Mikrofon gefunden", "No microphone found").to_string())?;
    let config = device.default_input_config().map_err(|e| crate::trf!("Mikrofon: {e}", "Microphone: {e}"))?;
    let channels = config.channels() as usize;
    let in_rate = config.sample_rate().0;
    let mut capture = Capture::new(in_rate, shared.clone(), sink.clone());
    let err_fn = |e| eprintln!("Audio-Eingabefehler: {e}");
    let stream_config: cpal::StreamConfig = config.clone().into();

    fn build<T>(
        device: &cpal::Device,
        cfg: &cpal::StreamConfig,
        channels: usize,
        mut capture: Capture,
        err_fn: impl FnMut(cpal::StreamError) + Send + 'static,
    ) -> Result<cpal::Stream, cpal::BuildStreamError>
    where
        T: SizedSample,
        f32: FromSample<T>,
    {
        device.build_input_stream(
            cfg,
            move |data: &[T], _: &_| {
                for frame in data.chunks(channels) {
                    let mut sum = 0.0;
                    for s in frame {
                        sum += <f32 as FromSample<T>>::from_sample_(*s);
                    }
                    capture.push(sum / channels as f32);
                }
            },
            err_fn,
            None,
        )
    }

    let in_stream = match config.sample_format() {
        cpal::SampleFormat::F32 => build::<f32>(&device, &stream_config, channels, capture, err_fn),
        cpal::SampleFormat::I16 => build::<i16>(&device, &stream_config, channels, capture, err_fn),
        cpal::SampleFormat::U16 => build::<u16>(&device, &stream_config, channels, capture, err_fn),
        cpal::SampleFormat::I32 => build::<i32>(&device, &stream_config, channels, capture, err_fn),
        other => {
            capture.flush();
            return Err(crate::trf!("Nicht unterstütztes Mikrofon-Format: {other:?}", "Unsupported microphone format: {other:?}"));
        }
    }
    .map_err(|e| crate::trf!("Mikrofon: {e}", "Microphone: {e}"))?;
    in_stream.play().map_err(|e| crate::trf!("Mikrofon: {e}", "Microphone: {e}"))?;
    Ok((in_stream, out_stream))
}

/// Öffnet einen Ausgabestream; `fill` bekommt einen Mono-Puffer und die Samplerate.
fn open_output(
    host: &cpal::Host,
    name: Option<&str>,
    fill: impl FnMut(&mut [f32], u32) + Send + 'static,
) -> Result<cpal::Stream, String> {
    let device = find_device(host, name, false).ok_or_else(|| crate::tr!("Kein Lautsprecher gefunden", "No speaker found").to_string())?;
    let config = device.default_output_config().map_err(|e| crate::trf!("Lautsprecher: {e}", "Speaker: {e}"))?;
    let channels = config.channels() as usize;
    let rate = config.sample_rate().0;
    let cfg: cpal::StreamConfig = config.clone().into();
    let err_fn = |e| eprintln!("Audio-Ausgabefehler: {e}");

    fn build<T>(
        device: &cpal::Device,
        cfg: &cpal::StreamConfig,
        channels: usize,
        rate: u32,
        mut fill: impl FnMut(&mut [f32], u32) + Send + 'static,
        err_fn: impl FnMut(cpal::StreamError) + Send + 'static,
    ) -> Result<cpal::Stream, cpal::BuildStreamError>
    where
        T: SizedSample + FromSample<f32>,
    {
        let mut mono: Vec<f32> = Vec::new();
        device.build_output_stream(
            cfg,
            move |data: &mut [T], _: &_| {
                let frames = data.len() / channels;
                mono.resize(frames, 0.0);
                fill(&mut mono, rate);
                for (frame, s) in data.chunks_mut(channels).zip(mono.iter()) {
                    let v = T::from_sample(s.clamp(-1.0, 1.0));
                    for out in frame {
                        *out = v;
                    }
                }
            },
            err_fn,
            None,
        )
    }

    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => build::<f32>(&device, &cfg, channels, rate, fill, err_fn),
        cpal::SampleFormat::I16 => build::<i16>(&device, &cfg, channels, rate, fill, err_fn),
        cpal::SampleFormat::U16 => build::<u16>(&device, &cfg, channels, rate, fill, err_fn),
        cpal::SampleFormat::I32 => build::<i32>(&device, &cfg, channels, rate, fill, err_fn),
        other => return Err(crate::trf!("Nicht unterstütztes Ausgabeformat: {other:?}", "Unsupported output format: {other:?}")),
    }
    .map_err(|e| crate::trf!("Lautsprecher: {e}", "Speaker: {e}"))?;
    stream.play().map_err(|e| crate::trf!("Lautsprecher: {e}", "Speaker: {e}"))?;
    Ok(stream)
}

/// Biquad-Tiefpass (RBJ), verhindert Aliasing beim Heruntertakten auf 16 kHz.
struct LowPass {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl LowPass {
    fn new(rate: f32, cutoff: f32) -> Self {
        let w0 = std::f32::consts::TAU * cutoff / rate;
        let alpha = w0.sin() / (2.0 * std::f32::consts::FRAC_1_SQRT_2);
        let cos = w0.cos();
        let a0 = 1.0 + alpha;
        Self {
            b0: (1.0 - cos) / 2.0 / a0,
            b1: (1.0 - cos) / a0,
            b2: (1.0 - cos) / 2.0 / a0,
            a1: -2.0 * cos / a0,
            a2: (1.0 - alpha) / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2 - self.a1 * self.y1 - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

/// Wandelt Mikrofon-Samples in 16-kHz-Pakete um.
struct Capture {
    step: f32,
    t: f32,
    prev: f32,
    filter: Option<LowPass>,
    frame: Vec<f32>,
    shared: Arc<AudioShared>,
    sink: FrameSink,
}

impl Capture {
    fn new(in_rate: u32, shared: Arc<AudioShared>, sink: FrameSink) -> Self {
        Self {
            step: in_rate as f32 / RATE as f32,
            t: 0.0,
            prev: 0.0,
            filter: (in_rate > RATE).then(|| LowPass::new(in_rate as f32, 7_000.0)),
            frame: Vec::with_capacity(FRAME),
            shared,
            sink,
        }
    }

    fn push(&mut self, s: f32) {
        let s = match &mut self.filter {
            Some(f) => f.process(s),
            None => s,
        };
        while self.t <= 1.0 {
            let v = self.prev + (s - self.prev) * self.t;
            self.frame.push(v);
            if self.frame.len() == FRAME {
                self.flush();
            }
            self.t += self.step;
        }
        self.t -= 1.0;
        self.prev = s;
    }

    fn flush(&mut self) {
        if self.frame.is_empty() {
            return;
        }
        if self.shared.muted.load(Ordering::Relaxed) {
            self.shared.set_my_level(0.0);
        } else {
            self.shared.set_my_level(rms(&self.frame));
            let data: Vec<u8> = self
                .frame
                .iter()
                .map(|&v| ulaw_encode((v.clamp(-1.0, 1.0) * 32767.0) as i16))
                .collect();
            (self.sink)(data);
        }
        self.frame.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ulaw_roundtrip_is_close() {
        for &s in &[0i16, 1, -1, 100, -100, 1000, -1000, 12345, -12345, 32767, -32768] {
            let d = ulaw_decode(ulaw_encode(s));
            let err = (d as i32 - s as i32).abs();
            // µ-law ist verlustbehaftet; Fehler wächst mit der Amplitude
            assert!(err <= (s as i32).abs() / 16 + 16, "s={s} d={d}");
        }
    }

    #[test]
    fn mixer_prebuffers_and_trims() {
        let shared = AudioShared::default();
        let peer = PeerId([7; 32]);
        let frame = vec![ulaw_encode(8000); FRAME];
        shared.push_remote(peer, &frame);
        // noch nicht genug vorgepuffert -> Stille
        assert_eq!(shared.mixer.lock().next_sample(), 0.0);
        for _ in 0..20 {
            shared.push_remote(peer, &frame);
        }
        let len = shared.mixer.lock().peers[&peer].buf.len();
        assert!(len <= MAX_BUFFER);
        assert!(shared.mixer.lock().next_sample() > 0.1);
        assert!(shared.is_speaking(&peer));
    }

    #[test]
    fn capture_produces_16k_frames() {
        let count = Arc::new(Mutex::new(0usize));
        let c2 = count.clone();
        let sink: FrameSink = Arc::new(move |d: Vec<u8>| {
            assert_eq!(d.len(), FRAME);
            *c2.lock() += 1;
        });
        let mut cap = Capture::new(48_000, Arc::new(AudioShared::default()), sink);
        for i in 0..48_000 {
            cap.push((i as f32 * 0.05).sin() * 0.5);
        }
        // 1 Sekunde Audio = 50 Pakete à 20 ms
        let n = *count.lock();
        assert!((49..=51).contains(&n), "n={n}");
    }
}
